"""HTTP strategy tests with real clock ticks, two matching services and isolated wallets."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from decimal import Decimal as D
import sqlite3
import uuid
from urllib.parse import urlencode
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
import test_trade_cooling as cooling

ROOT='/orders/twap'
def instruction(**fields):
    return dict(dict(market='spot',symbol='ETH',side='buy',quantity='0.02',price='2000',parts=2,interval=10,
                     delay=0,carry=True,leverage=1,contract=None,autoRepay=False),**fields)

def accept(q):return dict(kind='twap',terms=q['terms'],stamp=q['stamp'])

class Timed(ExpressCase):
    sandbox=True

    def setUp(self):
        super().setUp()
        self.a,self.uid,self.creds=self.user('timed')
        self.b,self.other,_=self.user('counter')
        for t in (self.a,self.b):
            self.f.cmd(t,'sandbox_fund')
            self.f.cmd(t,'sandbox_trade_assets')
            self.move(t,'futures',250)
        self.move(self.a,'spot',300)
        self.move(self.b,'spot','.5','ETH')
        self.wait_for(lambda:all((self.f.api('/market?venue='+v+'&symbol='+s)['mark'] or {}).get('fresh')
                                 for s,v in [('SOL','perp'),('ETH','spot')]))

    def quote(self,t=None,want=200,**params):
        return self.f.api(ROOT+'/preview',t or self.a,instruction(**params),want=want)

    def submit(self,q=None,*,t=None,want=200,key=None,**params):
        return self.f.api('/command',t or self.a,accept(q or self.quote(t,**params)),key or uuid.uuid4().hex,want=want)

    def rows(self,t=None,want=200,**params):
        return self.f.api(ROOT+'?'+urlencode(params),t or self.a,want=want)

    def detail(self,i,t=None,want=200,**params):
        return self.f.api(ROOT+'/events?'+urlencode(dict(params,id=i)),t or self.a,want=want)

    def view(self,i):
        return self.detail(i)['plan']

    def step(self,i,n):
        self.wait_for(lambda:self.view(i)['done']>=n,30)
        return self.detail(i)

    def op(self,i,action,want=200,t=None,**options):
        return self.f.cmd(t or self.a,'twap_control',id=i,action=action,want=want,**options)

    def audit(self,n,k):
        r=self.f.api('/staff/ledger/audit',self.admin)
        self.assertEqual((r['twapPlans'],r['twapOrders'],r['mismatches']),(n,k,0),r)
        for name in ['audit-wallets','audit-trade-fees','audit-order-limits','audit-support','audit-perp-closes','audit-spot-settlements']:
            self.f.cli(name)

    def test_spot_uneven_lots_partial_carry_with_pinned_fees_and_signed_history(self):
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol='ETH',expected='0',makerPpm=500,takerPpm=1000)
        self.f.cmd(self.a,'set_xlan_mode',expected='0',mode='earn')
        self.order(self.b,'sell','.004',1990)
        q=self.quote(quantity='.0201')
        self.assertEqual((q['terms']['minimum'],q['terms']['maximum'],q['terms']['funds']['required']),('0.01','0.0101','40.2'))
        rev=q['terms']['fees']['revision']
        key=uuid.uuid4().hex
        r=self.submit(q,key=key)
        i=r['id']
        d=self.step(i,1)
        self.assertEqual((d['plan']['state'],d['plan']['scheduled'],d['plan']['filled']),('running','0.0161','0.004'))
        self.assertEqual(self.wallet(self.a,'spot'),D('292.04'))
        self.assertEqual(self.wallet(self.a,'spot',field='held'),0)
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol='ETH',expected=rev,makerPpm=0,takerPpm=0)
        self.order(self.b,'sell','.0161',2000)
        d=self.step(i,2)
        p=d['plan']
        self.assertEqual((p['filled'],p['amount'],p['state'],p['attempts']),('0.0201','40.16','filled',2))
        self.assertEqual(p['average'],str((D('40.16')/D('.0201')).quantize(D('.00000001'))))
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.0200799'))
        self.assertEqual(self.wallet(self.a,asset='XLAN'),D('.00201'))
        self.assertEqual(self.wallet(self.a,'spot'),D('259.84'))
        for e in d['items']:
            o=self.f.api('/orders/receipt?order='+e['order'],self.a)['detail']
            self.assertEqual(o['twap'],dict(id=i,first=e['first']))
            self.assertEqual(o['filled'],e['filled'])
        self.assertEqual(self.submit(q,key=key),r)
        self.op(i,'cancel',want=422)
        self.audit(1,2)

    def test_two_services_and_restart_preserve_one_plan_one_child_per_due_time(self):
        self.order(self.b,'sell','.02',2000)
        q=self.quote()
        key=uuid.uuid4().hex
        with second_service(self.f) as other:
            with ThreadPoolExecutor(2) as pool:
                r,s=pool.map(lambda f:f.api('/command',self.a,accept(q),key),[self.f,other])
            self.assertEqual(r,s)
            self.step(r['id'],1)
        self.f.stop()
        self.f.start()
        d=self.step(r['id'],2)
        self.assertEqual([e['first'] for e in d['items']],[2,1])
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.02'))
        self.assertEqual(self.wallet(self.a,'spot'),260)
        self.audit(1,2)

    def test_proof_size_delay_user_permissions_and_lost_reply(self):
        self.assertEqual(self.quote(quantity='.005')['terms']['minimum'],'0.0025')
        for bad in [dict(interval=1),dict(delay=1),dict(parts=1),dict(parts=1441),dict(market='funding'),dict(quantity='.0049'),dict(quantity='.02001'),
                    dict(autoRepay=True),dict(leverage=5),dict(contract=uuid.uuid4().hex),dict(price='2000.001'),dict(quantity='1')]:
            self.quote(want=422,**bad)
        self.f.api(ROOT,want=401)
        for t in (self.admin,self.support):
            self.quote(t,want=403)
            self.rows(t,want=403)
        q=self.quote(delay=60)
        for k,v in [('quantity','0.04'),('price','2001'),('carry',False),('delay',0)]:
            j=deepcopy(q)
            j['terms']['spec'][k]=v
            self.submit(j,want=422)
        self.submit(q,t=self.b,want=422)
        key=uuid.uuid4().hex
        self.assertEqual(self.f.api(ROOT+'/resolve',self.a,accept(q),key)['status'],'abandoned')
        self.submit(q,key=key,want=409)
        new=uuid.uuid4().hex
        r=self.submit(q,key=new)
        self.assertEqual(self.f.api(ROOT+'/resolve',self.a,accept(q),new)['item'],r)
        self.submit(q,want=422)
        self.assertEqual(self.rows(self.b)['items'],[])
        self.detail(r['id'],self.b,want=422)
        self.op(r['id'],'cancel',t=self.b,want=422)
        self.assertEqual(self.wallet(self.a,'spot'),300)
        self.audit(1,0)


    def test_futures_pause_break_stop_open_keep_reduce_and_support_case(self):
        fields=dict(venue='perp',sym='SOL',leverage=5)
        self.order(self.b,'sell',1,100,**fields)
        terms=dict(market='futures',symbol='SOL',quantity='2',price='100',leverage=5)
        o=self.submit(**terms)['id']
        d=self.step(o,1)
        self.assertEqual((d['plan']['filled'],self.wallet(self.a,'futures',field='held')),('1',20))
        lot=self.f.api('/positions/risk?symbol=SOLUSDT',self.a)['selected']['id']
        self.op(o,'pause')
        first=self.f.api(cooling.ROOT+'/preview',self.a,dict(market='futures',days=1))
        self.assertEqual(first['terms']['impact']['twap'][0][:3],[o,'SOL','buy'])
        extra=self.submit(delay=60,**terms)['id']
        self.f.api('/command',self.a,cooling.body(first),uuid.uuid4().hex,want=422)
        self.order(self.b,'buy',1,103,intent='close',contract=lot,**fields)
        close=self.submit(market='futures',symbol='SOL',quantity='1',side='sell',price='103',contract=lot)['id']
        q=self.f.api(cooling.ROOT+'/preview',self.a,dict(market='futures',days=1))
        self.assertEqual({v[0] for v in q['terms']['impact']['twap']},{o,extra})
        self.f.api('/command',self.a,cooling.body(q),uuid.uuid4().hex)
        for i in (o,extra):
            self.assertEqual(self.view(i)['state'],'stopped')
            self.op(i,'resume',want=422)
        self.quote(want=403,**terms)
        tid=self.f.cmd(self.a,'ticket',receipt=dict(type='twap',id=close),body='核实分时平仓')['id']
        path='/tickets/'+tid+'/messages'
        self.assertIsNone(self.f.api(path,self.support)['caseReceipt'])
        self.f.cmd(self.support,'claim_ticket',id=tid)
        self.assertEqual(self.step(close,2)['plan']['state'],'filled')
        card=self.f.api(path,self.support)['caseReceipt']['current']
        self.assertEqual((card['intent'],card['filled'],card['average'],card['state']),('close','1','103','filled'))
        self.assertFalse(set(card)&{'contract','order','owner','balance','nonce','terms'})
        self.assertEqual(self.wallet(self.a,'futures'),253)
        self.assertEqual(self.wallet(self.a,'futures',field='held'),0)
        self.audit(3,3)

    def test_self_orders_untouched_no_carry_pause_resume_and_cancellation(self):
        self.move(self.a,'spot','.02','ETH')
        old=self.order(self.a,'sell','.01',1990)['id']
        i=self.submit(carry=False)['id']
        first=self.step(i,1)
        self.assertEqual(first['plan']['filled'],'0')
        self.assertEqual(first['plan']['scheduled'],'0.01')
        self.assertIn('自成交',first['items'][0]['note'])
        self.assertEqual(self.f.api('/orders/receipt?order='+old,self.a)['detail']['state'],'open')
        v=self.op(i,'pause')
        self.op(i,'resume',revision=0,want=422)
        key=uuid.uuid4().hex
        r=self.op(i,'resume',revision=v['revision'],nonce=key)
        self.assertEqual(self.op(i,'resume',revision=v['revision'],nonce=key),r)
        self.assertEqual(self.op(i,'cancel')['state'],'cancelled')
        self.assertEqual(self.view(i)['filled'],'0')
        self.assertEqual(self.wallet(self.a,'spot','ETH','held'),D('.01'))
        self.audit(1,1)
        self.f.cli('audit-self-trades')

    def test_delay_filters_limit_freeze_and_ban_retire_pending_work(self):
        delayed=[self.submit(delay=60)['id'] for _ in range(12)]
        self.quote(want=422)
        self.op(delayed[0],'pause')
        opts=dict(scope='platform',uid=self.uid,active='true',market='spot',limit=5)
        self.rows(t=self.a,want=403,**opts)
        self.rows(t=self.support,want=403,**opts)
        a=self.rows(t=self.admin,**opts)
        self.assertEqual([p['id'] for p in a['items']],delayed[::-1][:5])
        self.assertEqual(self.rows(t=self.admin,before=a['next'],**opts)['items'][0]['id'],delayed[-6])
        self.detail(delayed[0],self.support,scope='platform',want=403)
        self.assertEqual(self.detail(delayed[0],self.admin,scope='platform')['plan']['state'],'paused')
        for on in (True,False):
            self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=on,reason='测试账户限制')
        self.assertEqual(self.rows(active='true')['items'],[])
        self.assertEqual(len(self.rows(active='false')['items']),12)
        self.assertTrue(all(r['state']=='stopped' for r in self.rows()['items']))
        i=self.submit(delay=60)['id']
        self.f.cmd(self.admin,'user_control',target=self.uid,field='banned',value=True,reason='测试封禁')
        self.assertEqual(self.detail(i,self.admin,scope='platform')['plan']['state'],'stopped')
        self.audit(13,0)

    def test_atomicity_on_receipt_failure_then_auto_pause_and_safe_retry(self):
        self.order(self.b,'sell','.02',2000)
        with closing(sqlite3.connect(self.f.db)) as db:
            with db:db.execute("CREATE TRIGGER fail_schedule BEFORE INSERT ON twap_events BEGIN SELECT RAISE(ABORT,'receipt unavailable'); END")
            i=self.submit()['id']
            self.op(i,'pause',want=500)
            self.assertEqual(self.wallet(self.a,'spot','ETH'),0)
            self.assertEqual(self.wallet(self.a,'spot'),300)
            self.move(self.a,'funding',300,source='spot')
            with db:db.execute('DROP TRIGGER fail_schedule')
        self.wait_for(lambda:self.view(i)['state']=='paused')
        self.assertEqual(self.view(i)['attempts'],0)
        self.move(self.a,'spot',40)
        self.op(i,'resume',revision=1)
        self.assertEqual(self.step(i,1)['plan']['filled'],'0.01')
        self.op(i,'cancel')
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.01'))
        self.assertEqual(self.wallet(self.a,'spot'),20)
        self.audit(1,1)
        with closing(sqlite3.connect(self.f.db)) as db:
            with db,self.assertRaises(sqlite3.IntegrityError):db.execute("UPDATE twap_plans SET quantity=quantity+1")
            with db,self.assertRaises(sqlite3.IntegrityError):db.execute("DELETE FROM twap_events")
            with db:db.execute("UPDATE commands SET fingerprint='altered' WHERE json_extract(result,'$.kind')='twap'")
        self.assertGreater(self.f.api('/staff/ledger/audit',self.admin)['mismatches'],0)
# A TWAP never increases isolated debt, even when the product supports credit orders.
    def test_isolated_auto_repay_uses_fill_only_and_does_not_borrow(self):
        from test_margin_exit import terms
        self.f.cmd(self.admin,'sandbox_trade_assets')
        self.f.cmd(self.admin,'fund_pool',asset='ETH',quantity='0.05')
        self.move(self.a,'margin:ETH',120)
        self.f.cmd(self.a,'borrow',asset='ETH',symbol='ETH',quantity='0.01')
        self.order(self.b,'sell','0.02',2000)
        i=self.submit(market='margin',autoRepay=True)['id']
        self.step(i,1)
        self.assertEqual(self.me(self.a)['marginAccounts']['ETH']['assets']['ETH']['principal'],'0')
        problem=self.f.api('/margin/exits/preview',self.a,terms(),want=422)
        self.assertIn('TWAP',problem['error'])
        self.op(i,'cancel')
        self.assertEqual(self.wallet(self.a,'margin:ETH'),100)
        self.audit(1,1)
        self.f.cli('audit-isolated-margin')
