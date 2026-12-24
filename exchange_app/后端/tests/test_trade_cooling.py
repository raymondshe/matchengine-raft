"""Irrevocable trading breaks across account, matching, liquidation, borrowing and support."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from decimal import Decimal as D
import sqlite3
import time
import uuid
from urllib.parse import urlencode
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_position_leverage import plan,action
from test_margin_conditions import CreditCase,leg

ROOT='/trading/cooling'
KIND='trade_cooling'


def body(q):
    return dict(kind=KIND,terms=q['terms'],stamp=q['stamp'])


class Breaks(ExpressCase):
    sandbox=True

    def setUp(self):
        super().setUp()
        self.a,self.uid,self.creds=self.user('pause')
        self.b,self.other,_=self.user('other')
        for t in [self.a,self.b]:
            self.f.cmd(t,'sandbox_fund')
            self.move(t,'futures',300)
        self.wait_for(lambda:all((self.f.api('/market?venue=perp&symbol='+s)['mark'] or {}).get('fresh') for s in ['SOL','ETH']))

    def propose(self,market='futures',days=3,t=None,want=200):
        return self.f.api(ROOT+'/preview',t or self.a,dict(market=market,days=days),want=want)

    def submit(self,q=None,t=None,nonce=None,want=200,service=None):
        return (service or self.f).api('/command',t or self.a,body(q or self.propose()),nonce or uuid.uuid4().hex,want)

    def history(self,t=None,want=200,items=False,**kw):
        return self.f.api(ROOT+('/items' if items else '')+'?'+urlencode(kw),t or self.a,want=want)

    def post(self,t,side,price,size='1',**kw):
        return self.order(t,side,size,price,sym='SOL',venue='perp',leverage=5,**kw)

    def condition(self,**kw):
        return self.f.cmd(self.a,'perp_conditional',venue='perp',symbol='SOL',side='buy',workingType='mark',direction='above',
                          triggerPrice='102',quantity='1',leverage=5,type='limit',price='99',**kw)

    def bracket(self,**kw):
        return self.f.cmd(self.a,'perp_entry_order',venue='perp',symbol='SOL',side='buy',type='limit',price='100',quantity='2',
                          leverage=5,entryExit=dict(workingType='mark',takeProfit='105',stopLoss='95'),**kw)

    def position(self):
        return self.f.api('/positions/risk?symbol=SOLUSDT',self.a)['selected']['id']

    def prepare(self):
        self.post(self.b,'sell',100)
        self.parent=self.bracket()['id']
        self.lot=self.position()
        self.sell=self.post(self.a,'sell',109)['id']
        self.waiting=self.condition()['conditional']['id']
        self.closing=self.post(self.a,'sell',108,'.2',intent='close',contract=self.lot)['id']

    def audit(self,n=1):
        report=self.f.api('/staff/ledger/audit',self.admin)
        self.assertEqual((report['coolingPeriods'],report['mismatches']),(n,0),report)
        for cmd in ['audit-wallets','audit-support','audit-perp-conditions','audit-order-limits','audit-perp-closes']:
            self.f.cli(cmd)

    def test_protected_stop_executes_during_pause_without_undoing_the_cancel(self):
        self.prepare()
        self.submit()
        self.f.cmd(self.a,'cancel_order',id=self.closing)
        self.post(self.b,'buy',95,intent='close',contract=self.lot)
        self.f.prices['SOL']=95
        def protection():
            return self.f.api('/orders/receipt?order='+self.parent,self.a)['detail']['entryExit']
        self.wait_for(lambda:protection()['state']=='triggered',40)
        attempt,=protection()['attempts']
        self.assertEqual((attempt['leg'],attempt['price'],attempt['filled']),('stopLoss','95','1'))
        self.assertEqual(self.wallet(self.a,'futures','USDT','held'),0)
        self.assertEqual(self.wallet(self.a,'futures'),295)
        self.assertEqual(self.f.api('/positions/pnl',self.a)['totals']['pnl'],'-5')
        self.post(self.a,'buy',95,want=403)
        self.assertEqual(self.f.api('/positions/entry-exits/audit',self.admin)['mismatches'],0)
        self.audit()

    def test_two_writers_partial_fill_or_cancellation_one_release(self):
        from threading import Barrier
        order=self.post(self.a,'buy',100)['id']
        q=self.propose()
        key=uuid.uuid4().hex
        gate=Barrier(2,timeout=15)
        with second_service(self.f) as peer:
            self.wait_for(lambda:(peer.api('/market?venue=perp&symbol=SOL')['mark'] or {}).get('fresh'))
            def compete():
                gate.wait()
                return peer.cmd(self.b,'order',side='sell',price='100',quantity='0.4',symbol='SOL',
                                venue='perp',type='limit',leverage=5)
            with ThreadPoolExecutor(2) as pool:
                taker=pool.submit(compete)
                gate.wait()
                r=self.submit(q,nonce=key,want=(200,422))
                filled=D(taker.result()['filled'])
            if 'id' in r:
                self.assertEqual(filled,0)
            else:
                self.assertEqual(filled,D('0.4'))
                self.assertEqual(self.history()['items'],[])
                q=self.propose()
                key=uuid.uuid4().hex
                r=self.submit(q,nonce=key)
            self.assertEqual(self.submit(q,service=peer,nonce=key),r)
            self.assertEqual(D(r['impact']['release']),(1-filled)*20)
            self.assertEqual(self.wallet(self.a,'futures','USDT','held'),filled*20)
            self.assertEqual(self.wallet(self.a,'futures'),300-filled*20)
            self.assertEqual(self.f.api('/orders/receipt?order='+order,self.a)['detail']['state'],'cancelled')
        self.audit()

    def test_multi_page_review_same_sequence_after_restart_and_retry(self):
        for _ in range(64):
            self.post(self.a,'buy',100,'0.1')
        for _ in range(3):
            self.condition()
        q=self.propose()
        key=uuid.uuid4().hex
        self.assertEqual(self.wallet(self.a,'futures','USDT','held'),128)
        r=self.submit(q,nonce=key)
        self.assertEqual((r['impact']['orders'],r['impact']['conditions'],r['impact']['release']),(64,3,'128'))
        self.f.stop()
        self.f.start()
        self.assertEqual(self.submit(q,nonce=key),r)
        for token,scope in [(self.a,'mine'),(self.admin,'platform')]:
            collected=[]
            param=dict(items=True,scope=scope,reference=r['id'],limit=20)
            for _ in range(4):
                page=self.history(token,**param)
                collected.extend(page['items'])
                if not page['next']:break
                param['after']=page['next']
            self.assertIsNone(page['next'])
            self.assertEqual(collected,q['items'])
        self.assertEqual(self.wallet(self.a,'futures','USDT','held'),0)
        self.assertEqual(self.wallet(self.a,'futures'),300)
        self.audit()

    def test_partial_open_protection_and_reducing_order_survive_then_full_close(self):
        self.prepare()
        held=self.wallet(self.a,'futures',field='held')
        q=self.propose()
        i=q['terms']['impact']
        self.assertEqual((i['orders'],i['conditions'],D(i['release'])),(2,1,held-20))
        self.assertEqual({r['id'] for r in q['items']},{self.parent,self.sell,self.waiting})
        r=self.submit(q)
        self.assertEqual((r['market'],r['impact'],r['untilMs']-r['startedMs']),('futures',i,3*86400000))
        self.assertEqual(self.wallet(self.a,'futures',field='held'),20)
        self.assertEqual(self.wallet(self.a,'futures'),280)
        for oid,state in [(self.parent,'cancelled'),(self.sell,'cancelled'),(self.closing,'open')]:
            data=self.f.api('/orders/receipt?order='+oid,self.a)['detail']
            self.assertEqual(data['state'],state)
            if oid==self.parent:self.assertEqual(data['entryExit']['state'],'armed')
        self.assertEqual(self.f.api('/perp/conditions?id='+self.waiting,self.a)['items'][0]['state'],'cancelled')
        self.assertEqual(self.f.api('/positions/pnl',self.a)['totals']['pnl'],'0')
        self.assertEqual(self.f.api(ROOT+'/items?reference='+r['id'],self.a)['items'],q['items'])
        self.f.cmd(self.a,'cancel_order',id=self.closing)
        self.post(self.b,'buy',103,intent='close',contract=self.lot)
        self.post(self.a,'sell',103,intent='close',contract=self.lot)
        self.assertEqual(self.wallet(self.a,'futures',field='held'),0)
        self.assertEqual(self.wallet(self.a,'futures'),303)
        self.assertEqual(self.f.api('/positions/pnl',self.a)['totals']['pnl'],'3')
        self.audit()

    def test_futures_restrictions_preexisting_leverage_preview_and_risk_reduction(self):
        self.post(self.a,'buy',100)
        self.post(self.b,'sell',100)
        lot=self.position()
        up=plan(self.f,self.a,lot,10,True)
        self.submit()
        self.post(self.a,'buy',100,want=403)
        self.post(self.a,'sell',100,kind='market',want=403)
        self.order(self.a,'sell','0.01',2000,venue='perp',leverage=5,want=403)
        self.condition(want=403)
        self.bracket(want=403)
        self.f.api('/orders/balance-size',self.a,dict(venue='perp',wallet='futures',symbol='SOL',percent=25,unit='base',type='limit',price='100',side='buy'),want=403)
        self.f.api('/positions/reversals/preview',self.a,dict(contract=lot,leverage=5,bandBps=100),want=403)
        self.f.cmd(self.a,'position_leverage',**action(up),want=403)
        plan(self.f,self.a,lot,10,want=403)
        base='/positions/margin?contract='+lot
        self.f.api(base+'&direction=remove&amount=1',self.a,want=403)
        add=self.f.api(base+'&direction=add&amount=1',self.a)['proposal']
        self.f.cmd(self.a,'position_margin',contract=lot,direction='add',amount='1',quote=add['quote'])
        down=plan(self.f,self.a,lot,3)
        self.f.cmd(self.a,'position_leverage',**action(down))
        self.assertEqual(self.f.api(base,self.a)['leverage'],3)
        self.move(self.a,'spot',50)
        self.order(self.a,'buy','.01',2000)
        self.post(self.b,'sell',101)
        self.audit()

    def test_snapshot_race_stale_quantity_same_amount_and_failed_release_rollback(self):
        old=self.post(self.a,'buy',99)['id']
        q=self.propose()
        self.f.cmd(self.a,'cancel_order',id=old)
        self.post(self.a,'buy',99)
        self.submit(q,want=422)
        q=self.propose()
        self.post(self.b,'sell',99,'.3')
        self.submit(q,want=422)
        back=self.propose()
        cash=self.wallet(self.a,'futures')
        with closing(sqlite3.connect(self.f.db)) as db:
            with db:db.execute("CREATE TRIGGER stop_receipt BEFORE INSERT ON trade_cooling_items BEGIN SELECT RAISE(ABORT,'test history unavailable'); END")
            self.submit(back,want=500)
            self.assertEqual(self.wallet(self.a,'futures'),cash)
            self.assertEqual(self.history()['items'],[])
            self.assertEqual(back['items'],self.propose()['items'])
            with db:db.execute('DROP TRIGGER stop_receipt')
        self.submit(back)
        self.audit()

    def test_two_processes_compete_then_same_key_repeats_and_restart(self):
        self.prepare()
        q=self.propose()
        with second_service(self.f) as peer:
            jobs=[(srv,uuid.uuid4().hex) for srv in (self.f,peer)]
            def start(pair):
                return self.submit(q,service=pair[0],nonce=pair[1],want=(200,403))
            with ThreadPoolExecutor(2) as pool:rows=list(pool.map(start,jobs))
            self.assertEqual(sum('id' in r for r in rows),1)
            index=next(k for k,v in enumerate(rows) if 'id' in v)
            key=jobs[index][1]
            r=rows[index]
            self.assertEqual(self.submit(q,service=peer,nonce=key),r)
            self.assertEqual(self.submit(q,nonce=key),r)
            self.assertEqual(peer.api(ROOT,self.a)['active']['futures']['id'],r['id'])
            peer.cmd(self.a,'order',venue='perp',symbol='SOL',side='buy',type='limit',price='100',quantity='1',leverage=5,want=403)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.submit(q,nonce=key),r)
        self.propose(days=1,want=403)
        self.f.cmd(self.admin,'user_control',field='frozen',target=self.uid,value=True,reason='核对设备')
        self.assertEqual(self.history()['active']['futures']['id'],r['id'])
        self.f.cmd(self.admin,'user_control',field='frozen',target=self.uid,value=False,reason='完成核对')
        self.post(self.a,'sell',100,want=403)
        self.assertEqual(self.me(self.a)['cooling']['futures']['id'],r['id'])
        self.audit()

    def test_decline_tampering_privilege_session_and_resolve_before_or_after_post(self):
        for t in [self.admin,self.support]:
            self.propose(t=t,want=403)
            self.history(t,want=403)
        self.f.api(ROOT,want=401)
        self.propose(days=2,want=422)
        self.propose(market='all',want=422)
        q=self.propose(days=30)
        self.submit(q,t=self.b,want=422)
        for field,val in [('days',1),('market','margin'),('owner',self.other),('expiresMs',q['terms']['expiresMs']+10000)]:
            bad=deepcopy(q)
            bad['terms'][field]=val
            self.submit(bad,want=422)
        key=uuid.uuid4().hex
        def resolve(n):return self.f.api(ROOT+'/resolve',self.a,body(q),n)
        self.assertEqual(resolve(key)['status'],'abandoned')
        self.submit(q,nonce=key,want=409)
        new=uuid.uuid4().hex
        r=self.submit(q,nonce=new)
        self.assertEqual(resolve(new)['item'],r)
        self.f.cmd(self.admin,'cancel_cooling',id=r['id'],want=422)
        self.assertEqual(self.history()['items'][0]['days'],30)
        self.audit()
    def test_customer_history_filter_and_support_privacy(self):
        self.prepare()
        r=self.submit()
        second=self.submit(self.propose('margin',1))
        self.assertEqual({row['id'] for row in self.history(active='true')['items']},{r['id'],second['id']})
        self.assertTrue(self.history()['active']['margin'])
        opts=dict(scope='platform',uid=self.uid)
        self.history(self.support,want=403,**opts)
        self.history(self.a,want=403,**opts)
        self.history(uid=self.other,want=403)
        first=self.history(self.admin,limit=1,**opts)
        self.assertEqual(first['items'][0]['id'],second['id'])
        self.assertEqual(self.history(self.admin,before=first['next'],**opts)['items'][0]['id'],r['id'])
        detail=dict(items=True,reference=r['id'],limit=1)
        self.history(self.b,want=422,**detail)
        self.history(self.support,want=403,scope='platform',**detail)
        page=self.history(**detail)
        self.assertNotEqual(page['items'],self.history(**detail,after=page['next'])['items'])
        self.assertEqual(self.history(self.admin,scope='platform',**detail)['items'],page['items'])
        ref=dict(type=KIND,id=r['id'])
        self.f.cmd(self.b,'ticket',receipt=ref,body='查他人记录',want=422)
        ticket=self.f.cmd(self.a,'ticket',receipt=ref,body='确认冷静期结束时间')['id']
        path='/tickets/'+ticket+'/messages'
        self.assertIsNone(self.f.api(path,self.support)['caseReceipt'])
        self.f.cmd(self.support,'claim_ticket',id=ticket)
        card=self.f.api(path,self.support)['caseReceipt']['current']
        self.assertEqual(set(card),{'state','created','amount','asset','startedMs','untilMs','conditions','orders'})
        self.assertEqual((card['state'],card['amount'],card['orders'],card['untilMs']),('futures','3',2,r['untilMs']))
        records=self.f.api('/tickets/records?type='+KIND,self.a)['items']
        self.assertEqual([v['amount'] for v in records],['1','3'])
        self.audit(2)

    def test_database_guards_and_independent_audit_detect_changed_approval(self):
        self.prepare()
        r=self.submit()
        with closing(sqlite3.connect(self.f.db)) as db:
            for s in ["UPDATE trade_cooling SET days=1","DELETE FROM trade_cooling","DELETE FROM trade_cooling_items"]:
                with self.assertRaises(sqlite3.IntegrityError),db:db.execute(s)
            with self.assertRaisesRegex(sqlite3.IntegrityError,'cooling futures'),db:
                db.execute("""INSERT INTO orders(id,uid,venue,wallet,side,symbol,price,quantity,remaining,reserve,lev,intent,contract_id,state,created,kind)
                 VALUES('new',?,'perp','futures','buy','SOL',10000000000,100000000,100000000,0,5,'open','','open',unixepoch(),'limit')""",(self.uid,))
            with db:db.execute("UPDATE commands SET fingerprint='corrupt' WHERE uid=? AND json_extract(result,'$.id')=?",(self.uid,r['id']))
            report=self.f.api('/staff/ledger/audit',self.admin)
            self.assertGreater(report['mismatches'],0)
            self.assertIn('冷静期',str(report['issues']))
            from test_ledger_recovery import command
        command(self.f,'audit-wallets',ok=False)


class MarginBreak(CreditCase):
    def start(self):
        q=self.f.api(ROOT+'/preview',self.a,dict(market='margin',days=7))
        self.assertEqual(q['items'],[])
        return self.f.api('/command',self.a,body(q),uuid.uuid4().hex)

    def test_actual_manual_auto_and_condition_credit_blocked_own_funds_and_repay_work(self):
        self.collateral(cash=50,eth='.25')
        self.f.cmd(self.a,'borrow',asset='USDT',symbol='ETH',quantity='20')
        self.assertEqual(self.principal('USDT'),20)
        self.assertGreater(D(self.me(self.a)['marginAccounts']['ETH']['assets']['USDT']['maxBorrow']),0)
        self.start()
        self.assertEqual(self.me(self.a)['marginAccounts']['ETH']['assets']['USDT']['maxBorrow'],'0')
        self.f.cmd(self.a,'borrow',asset='USDT',symbol='ETH',quantity='20',want=403)
        self.order(self.a,'buy','.1',2000,wallet='margin',sideEffectType='MARGIN_BUY',maxBorrow='200',want=403)
        self.place(**self.terms(),want=403)
        self.assertEqual(self.principal('USDT'),20)
        self.f.cmd(self.a,'repay',asset='USDT',symbol='ETH',repayAll=True)
        self.assertEqual(self.principal('USDT'),0)
        self.order(self.m,'sell','.01',2000)
        self.assertEqual(self.order(self.a,'buy','.01',2000,wallet='margin')['filled'],'0.01')
        self.assertEqual(self.wallet(self.a,'margin:ETH','ETH'),D('.26'))
        self.assertEqual(self.f.api('/staff/ledger/audit',self.admin)['mismatches'],0)

    def test_deferred_credit_refused_on_fill_but_primary_executes(self):
        self.collateral(cash=300,eth=0)
        group=self.f.cmd(self.a,'spot_order_list',venue='spot',wallet='margin',symbol='ETH',side='buy',type='limit',price='1950',
            quantity='.05',followUp=dict(sizing='fixed',quantity='.14',takeProfit=leg('maker',2050),stopLoss=leg('limit',1890,1900),
                                         sideEffectType='AUTO_BORROW_REPAY',maxBorrow='.1',autoRepayAtCancel=True))
        self.start()
        self.order(self.m,'sell','.05',1950)
        r=self.f.api('/spot/order-lists?id='+group['id'],self.a)['items'][0]
        self.assertEqual((r['working']['state'],r['state']),('filled','rejected'))
        self.assertIn('冷静期',str(r))
        self.assertEqual(self.principal('ETH'),0)
        self.assertEqual(self.wallet(self.a,'margin:ETH','ETH'),D('.05'))
        self.f.cli('audit-wallets')
