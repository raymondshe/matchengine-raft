"""Batch exchange of funded small balances. Every test uses a separate service and ledger."""
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_email_security import new_device
from test_ledger_recovery import command
from run_ledger_recovery import keys, handoff

ROOT='/convert/small'
HISTORY=ROOT+'/history'
KIND='convert_small'
SMALL=dict(USDT='3',BTC='0.0001',ETH='0.002',SOL='0.05')


def body(q):
    return dict(kind=KIND,quote=q['id'],proof=q['proof'])


class Small(ExpressCase):
    sandbox=True

    def setUp(self):
        self.prepare()

    def prepare(self,admin_balances=True):
        super().setUp()
        self.a,self.uid,self.creds=self.user('small-balances')
        self.b,self.other,_=self.user('other-balances')
        for token in ((self.a,self.b,self.admin) if admin_balances else (self.a,self.b)):
            self.f.cmd(token,'sandbox_trade_assets')
            self.f.cmd(token,'sandbox_admin_fund' if token==self.admin else 'sandbox_fund')
        self.wait_for(lambda:all((self.f.api('/market?venue=spot&symbol='+s)['mark'] or {}).get('fresh') for s in ['SOL','ETH','BNB','BTC']))

    def fund(self,t=None,basket=None):
        for asset,n in (basket or SMALL).items():
            self.move(t or self.a,'spot',n,asset)

    def stock(self,n='1',asset='BNB',action='add'):
        return self.f.cmd(self.admin,'convert_inventory',asset=asset,direction=action,quantity=n)

    def options(self,t=None,wallet='spot',target='BNB',cap=20,want=200):
        return self.f.api(ROOT+f'?wallet={wallet}&target={target}&ceiling={cap}',t or self.a,want=want)

    def picks(self,t=None,**options):
        data=self.options(t,**options)
        return dict(wallet=data['wallet'],target=data['target'],ceiling=data['ceiling'],
                    items=[{k:x[k] for k in ('asset','free','held')} for x in data['items'] if not x.get('reason')])

    def preview(self,selection=None,t=None,want=200,**options):
        return self.f.api(ROOT+'/quote',t or self.a,selection or self.picks(t,**options),want=want)

    def submit(self,q,t=None,server=None,want=200,nonce=None,**kw):
        return (server or self.f).api('/command',t or self.a,body(q),nonce or uuid.uuid4().hex,want=want,**kw)

    def sql(self,sql,args=()):
        with closing(sqlite3.connect(self.f.db)) as c,c:
            return c.execute(sql,args).fetchall()

    def snapshot(self):
        return [self.sql('SELECT * FROM '+name+' ORDER BY 1,2') for name in
                ('wallets','movements','convert_fills','convert_events','small_batches','small_legs')]

    def audit(self,n):
        report=self.f.api('/staff/convert/audit',self.admin)
        self.assertEqual((report['mismatches'],report['smallBatches'],report['smallDifferences']),(0,n,0),report)
        for cmd in ('audit-wallets','audit-convert','audit-support'):
            self.f.cli(cmd)

    def test_four_assets_to_bnb_exact_money_and_cooldown(self):
        self.fund()
        self.stock()
        data=self.picks()
        self.assertEqual({x['asset']:x['free'] for x in data['items']},SMALL)
        before=self.snapshot()
        q=self.preview(data)
        self.assertEqual((q['gross'],q['fee'],q['receive']),('0.045','0.0009','0.0441'))
        self.assertEqual(q['expiresMs']-q['issuedMs'],10000)
        self.assertEqual(before,self.snapshot())
        key=uuid.uuid4().hex
        r=self.submit(q,nonce=key)
        self.assertEqual(self.submit(q,nonce=key),r)
        self.assertEqual(r['id'],q['id'])
        self.assertEqual(r['nextMs']-r['atMs'],3600000)
        self.assertEqual(self.options()['nextMs'],r['nextMs'])
        self.assertEqual(self.wallet(self.a,'spot','BNB'),D('0.0441'))
        self.assertEqual(self.wallet(self.admin,'convert_inventory','BNB'),D('0.9559'))
        for row in r['items']:
            self.assertEqual(self.wallet(self.a,'spot',row['asset']),0)
            self.assertEqual(self.wallet(self.admin,'convert_inventory',row['asset']),D(row['pay']))
            for t,n in [(self.a,2),(self.admin,4)]:
                receipt=self.f.api('/convert/fills/'+row['fill'],t)
                self.assertEqual(len(receipt['movements']),n)
                self.assertEqual(receipt['fill']['smallBatch'],r['id'])
                self.assertEqual('dealer' in receipt['fill'],t==self.admin)
            self.assertEqual(self.f.api(HISTORY+'?reference='+row['fill'],self.a)['items'],[r])
        self.assertEqual([e['smallBatch'] for e in self.f.api('/convert/history',self.a)['items']],[r['id']]*4)
        self.move(self.a,'futures','0.04','BNB',source='spot')
        self.assertEqual(self.wallet(self.a,'futures','BNB'),D('0.04'))
        self.fund()
        self.assertIn('每小时',self.preview(want=422)['error'])
        self.submit(q,want=422)
        self.audit(1)

    def test_atomic_insufficient_combined_stock_and_last_posting_error(self):
        self.fund()
        self.stock('0.02')
        data=self.picks()
        self.assertEqual(len(data['items']),4)
        self.assertIn('库存不足',self.preview(data,want=422)['error'])
        self.stock('0.04')
        q=self.preview(data)
        self.stock('0.02',action='remove')
        before=self.snapshot()
        self.submit(q,want=422)
        self.assertEqual(before,self.snapshot())
        self.stock('0.02')
        self.sql("CREATE TRIGGER fail_last BEFORE INSERT ON small_legs WHEN NEW.ordinal=3 BEGIN SELECT RAISE(ABORT,'test final leg'); END")
        before=self.snapshot()
        key=uuid.uuid4().hex
        self.submit(q,nonce=key,want=500)
        self.assertEqual(before,self.snapshot())
        self.sql("DROP TRIGGER fail_last")
        self.submit(q,nonce=key)
        self.audit(1)

    def test_holds_floor_thresholds_and_all_wallet_targets(self):
        self.fund(basket=dict(USDT='5',ETH='0.01',SOL='0.1',BTC='0.00001'))
        self.stock()
        self.assertEqual([r['asset'] for r in self.picks(cap=5)['items']],['BTC'])
        self.assertEqual([r['asset'] for r in self.picks(cap=10)['items']],['USDT','BTC'])
        oid=self.order(self.a,'sell','0.05','108',sym='SOL')['id']
        self.assertEqual({r['asset'] for r in self.picks(cap=10)['items']},{'BTC','USDT'})
        q=self.preview()
        self.assertEqual(len(q['items']),3)
        r=self.submit(q)
        self.assertEqual(self.wallet(self.a,'spot','SOL',field='held'),D('.05'))
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.01'))
        self.f.cmd(self.a,'cancel_order',id=oid)
        self.assertEqual(self.wallet(self.a,'spot','SOL'),D('.05'))
        self.assertEqual(self.options(wallet='funding',target='USDT')['nextMs'],r['nextMs'])
        self.audit(1)

    def test_two_services_one_allowance_even_for_disjoint_assets_and_nonce_replays(self):
        self.stock()
        self.fund()
        selection=self.picks()
        group=selection['items']
        key=uuid.uuid4().hex
        with second_service(self.f) as peer,ThreadPoolExecutor(6) as pool:
            quotes=[self.preview({**selection,'items':group[:2]}),self.preview({**selection,'items':group[2:]})]
            result=list(pool.map(lambda i:self.submit(quotes[i%2],server=[self.f,peer][i%2],
                nonce=key+str(i%2),want=(200,422)),range(6)))
        success=[r for r in result if 'id' in r]
        self.assertEqual(len(success),3)
        self.assertTrue(all(r==success[0] for r in success))
        self.assertEqual(self.sql('SELECT count(*) FROM convert_fills'),[(2,)])
        self.audit(1)

    def test_distinct_targets_and_nontradeable_atoms(self):
        for target in ['ETH','BTC','USDT','BNB']:
            self.stock('0.003' if target=='BTC' else ('70' if target=='USDT' else '0.25'),target)
        self.fund(basket={'USDT':'1','SOL':'0.00000001'})
        for target,net in [('ETH','0.00049'),('BTC','0.00001633'),('BNB','0.00245')]:
            data=self.picks(target=target)
            self.assertEqual([p['asset'] for p in data['items']],['USDT'])
            self.assertEqual(self.preview(data)['receive'],net)
        self.assertEqual(self.preview(target='USDT')['receive'],'0.00000098')
        self.move(self.a,'spot','9.90',asset='SOL')
        self.assertEqual(self.preview(wallet='funding',target='USDT')['receive'],'9.79999902')
        self.submit(self.preview(wallet='funding',target='USDT'))
        self.assertEqual(self.wallet(self.a,'spot','USDT'),D('10.79999902'))
        self.assertEqual(self.wallet(self.a,'funding','SOL'),0)
        self.audit(1)

    def test_no_tampering_shifted_balance_stale_session_or_destination(self):
        self.fund()
        self.stock()
        data=self.picks()
        for patch in [dict(target='XLAN'),dict(wallet='margin:SOL'),dict(ceiling=15),
                      dict(items=[]),dict(items=[data['items'][0]]*2),dict(recipient=self.other)]:
            self.preview({**data,**patch},want=(400,422))
        self.f.api(ROOT+'/quote',self.admin,data,want=403)
        self.f.api(ROOT+'/quote',self.support,data,want=403)
        q=self.preview(data)
        fake={**q,'proof':'x'+q['proof'][1:]}
        self.submit(fake,want=422)
        self.submit(q,t=self.b,want=422)
        self.submit({**q,'id':uuid.uuid4().hex},want=422)
        self.f.api('/command',self.a,{**body(q),'target':'BTC'},uuid.uuid4().hex,want=422)
        self.move(self.a,'spot','0.1','USDT')
        before=self.snapshot()
        self.submit(q,want=422)
        self.preview(data,want=422)
        self.assertEqual(self.snapshot(),before)
        q=self.preview()
        self.f.cmd(self.admin,'user_control',field='frozen',target=self.uid,value=True,reason='账户保护测试')
        self.submit(q,want=(403,422))
        self.f.cmd(self.admin,'user_control',field='frozen',target=self.uid,value=False,reason='恢复账户测试')
        q=self.preview()
        device=new_device()
        fresh=self.f.api('/login',data={**self.creds,**self.f.email_proof('device',self.creds,device)},device=device)['token']
        self.submit(q,want=401)
        self.submit(q,t=fresh,device=device,want=422)
        self.audit(0)

    def test_abandon_before_arrival_support_and_scoped_history(self):
        self.stock()
        self.fund()
        q=self.preview()
        key=uuid.uuid4().hex
        def resolve(key,action):
            return self.f.api('/convert/requests/'+action,self.a,body(q),key)
        self.assertEqual(resolve(key,'receipt')['status'],'missing')
        self.assertEqual(resolve(key,'abandon')['status'],'abandoned')
        self.submit(q,nonce=key,want=(409,422))
        self.assertEqual(self.options()['nextMs'],0)
        q=self.preview()
        key=uuid.uuid4().hex
        r=self.submit(q,nonce=key)
        self.assertEqual(resolve(key,'abandon')['item'],r)
        self.f.api(HISTORY,want=401)
        for t in [self.a,self.support]:
            self.f.api(HISTORY+'?scope=platform',t,want=403)
        self.f.api(HISTORY+'?uid='+self.other,self.a,want=422)
        self.assertEqual(self.f.api(HISTORY+'?reference='+r['id'],self.b)['items'],[])
        self.assertEqual(self.f.api(HISTORY+'?scope=platform&uid='+self.uid+'&target=BNB',self.admin)['items'],[r])
        self.assertEqual(self.f.api(HISTORY+'?target=ETH',self.a)['items'],[])
        ref=dict(type=KIND,id=r['id'])
        self.f.cmd(self.b,'ticket',receipt=ref,body='查别人的记录',want=422)
        tid=self.f.cmd(self.a,'ticket',receipt=ref,body='请核对这批小额兑换')['id']
        path='/tickets/'+tid+'/messages'
        self.assertIsNone(self.f.api(path,self.support)['caseReceipt'])
        self.f.cmd(self.support,'claim_ticket',id=tid)
        card=self.f.api(path,self.support)['caseReceipt']['current']
        self.assertEqual([x['fill'] for x in card['items']],[x['fill'] for x in r['items']])
        for field in ['proof','owner','dealer','free','held','nonce']:
            self.assertNotIn(field,str(card))
        self.assertEqual(self.f.api('/tickets/records?type=convert_small',self.a)['items'][0]['key'],ref)
        self.audit(1)

    def test_perpetual_discount_and_signed_recovery(self):
        self.fund()
        self.stock()
        q=self.preview()
        key=uuid.uuid4().hex
        r=self.submit(q,nonce=key)
        self.move(self.a,'futures',r['receive'],'BNB',source='spot')
        for t in (self.a,self.b):self.move(t,'futures',100)
        self.f.cmd(self.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=200,takerPpm=500,expected='0')
        self.f.cmd(self.a,'set_perp_bnb_fee',enabled=True,expected='0')
        args=dict(sym='SOL',venue='perp',leverage=10)
        order=self.order(self.a,'buy',1,100,**args)['id']
        self.order(self.b,'sell',1,100,**args)
        commission=self.f.api('/orders/receipt?order='+order,self.a)['items'][0]['commission']
        self.assertEqual((commission['asset'],commission['paid']),('BNB','0.000045'))
        self.assertEqual(self.wallet(self.a,'futures','BNB'),D('0.044055'))
        self.audit(1)
        secured=keys(self.f)
        self.f.stop()
        handoff(self.f,*secured)
        self.assertEqual(self.submit(q,nonce=key),r)
        self.assertEqual(self.f.api(HISTORY,self.a)['items'],[r])
        self.assertEqual(self.options()['nextMs'],r['nextMs'])
        self.f.cli('audit-trade-fees')
        self.audit(1)

    def test_immutable_terms_and_corrupted_copy(self):
        self.stock()
        self.fund()
        self.submit(self.preview())
        self.audit(1)
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("UPDATE small_batches SET fee=0")
        for i,damage in enumerate([
            'UPDATE small_batches SET fee=fee+1',
            'UPDATE small_legs SET held=held+1',
            'UPDATE small_legs SET live_from=live_from*3',
            "UPDATE commands SET fingerprint='wrong' WHERE nonce IN (SELECT nonce FROM small_batches)",
            'DELETE FROM small_legs WHERE ordinal=0',
            'DROP TABLE small_legs',
            'DROP TABLE small_batches',
        ]):
            path=self.f.path/('copy-'+str(i)+'.sqlite3')
            with closing(sqlite3.connect(self.f.db)) as src,closing(sqlite3.connect(path)) as db,db:
                src.backup(db)
                for t in ['small_batch_fixed','small_leg_fixed','small_leg_keep']:db.execute('DROP TRIGGER '+t)
                db.execute(damage)
            command(self.f,'audit-convert',db=path,ok=False)

    def test_live_cross_movement_guard_preserves_every_coin(self):
        self.fund()
        self.stock()
        q=self.preview()
        before=self.snapshot()
        # Both marks move less than 5%, but SOL/BNB has moved more than 5%.
        self.f.prices.update(SOL=104,BNB=384)
        # The normal ten-second polling interval is as long as the quote.
        # A second writer obtains both new samples at startup, inside the quote window.
        with second_service(self.f):
            self.wait_for(lambda:all(self.f.api('/market?venue=spot&symbol='+s)['mark']['price']==str(p)
                                     for s,p in [('SOL',104),('BNB',384)]),8)
        self.assertIn('偏离',self.submit(q,want=422)['error'])
        self.assertEqual(before,self.snapshot())
        new=self.preview()
        self.assertNotEqual(q['receive'],new['receive'])
        self.assertEqual(self.submit(new)['receive'],new['receive'])
        self.audit(1)

    def test_price_crossing_display_limit_and_query_errors(self):
        self.stock()
        self.fund(basket={'SOL':'0.1999'})
        q=self.preview()
        self.f.api(ROOT+'?wallet=funding&ceiling=5',self.a,want=422)
        self.f.api(HISTORY+'?scope=mine&dealer=someone',self.a,want=422)
        self.f.prices['SOL']=101
        with second_service(self.f):
            self.wait_for(lambda:self.f.api('/market?venue=spot&symbol=SOL')['mark']['price']=='101',8)
        self.assertIn('超限',self.submit(q,want=422)['error'])
        self.assertEqual(self.wallet(self.a,'spot','SOL'),D('0.1999'))
        self.assertEqual(self.options()['nextMs'],0)
        self.audit(0)
