"""Site trade triggers, single collateral, order-list lifecycle and owner isolation."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import sqlite3
import uuid
from urllib.parse import urlencode
from test_platform import PlatformCase


def leg(execution, price, trigger=None, tif=None):
    value = dict(execution=execution, price=str(price))
    if trigger is not None:
        value['trigger'] = str(trigger)
    if tif:
        value['timeInForce'] = tif
    return value


class SpotConditions(PlatformCase):
    def setUp(self):
        self.tokens = []
        self.a, self.uid = self.fund('planowner')
        self.b, _ = self.fund('plancounter')
        self.c, _ = self.fund('planmarket')
        if not self.f.api('/market?symbol=ETH&venue=spot')['fills']:
            err=self.place(None,leg('market',2090,2050),want=422)
            self.assertIn('尚无本站现货成交',err['error'])
        self.print_at(2000)

    def fund(self, name, wallet='spot'):
        t, uid, _ = self.user(name)
        self.credit(t, 5000)
        self.credit(t, 2, native=True)
        self.move(t, wallet, 5000)
        self.move(t, wallet, 2, 'ETH')
        self.tokens.append(t)
        return t, uid

    def print_at(self, price, q='.01'):
        self.order(self.b, 'sell', q, price)
        return self.order(self.c, 'buy', q, price)

    def place(self, take=None, stop=None, *, side='buy', qty='.1', wallet='spot', t=None, **more):
        return self.f.cmd(t or self.a, 'spot_condition', symbol='ETH', wallet=wallet, side=side,
                          quantity=qty, takeProfit=take, stopLoss=stop, **more)

    def history(self, t=None, **query):
        return self.f.api('/spot/conditions?'+urlencode(query),t or self.a)

    def row(self, order, t=None):
        return self.history(t,id=order['id'])['items'][0]

    def held(self, asset='USDT', t=None, wallet='spot'):
        return self.wallet(t or self.a, wallet, asset, 'held')

    def tearDown(self):
        for t in self.tokens:
            for plan in self.history(t,state='active')['items']:
                self.f.cmd(t,'cancel_spot_condition',id=plan['id'])
            for o in self.me(t)['orders']:
                if o['state']=='open':
                    self.f.cmd(t,'cancel_order',id=o['id'])
        super().tearDown()

    def test_validation_requires_real_trade_or_correct_ticks_thresholds_and_single_reserve(self):
        for take,stop,q in [(None,None,'.1'),(leg('maker',1950),None,'.1'),(None,leg('maker',2100),'.1'),
                            (None,leg('market',2050,1999),'.1'),(leg('limit',1950,2000),None,'.1'),
                            (leg('limit',2050,1950),leg('limit',2100,2050),'.1'),(None,leg('market',2100,'2000.001'),'.1'),
                            (None,leg('limit',2100,2050,'GTX'),'.1'),(None,leg('limit',2100,2050),'.0001'),
                            (leg('market',2000,1990),None,'.10001'),(None,leg('limit',2100,2050),'10')]:
            self.place(take,stop,qty=q,want=422)
        plan=self.place(leg('limit',1940,1950),leg('market',2100,2050))
        self.assertEqual((plan['reserved'],plan['asset'],self.held()),('210','USDT',210))
        self.assertIsNone(self.row(plan)['order'])
        self.assertEqual(self.history(self.b,id=plan['id'])['items'],[])
        self.f.cmd(self.b,'cancel_spot_condition',id=plan['id'],want=422)
        self.f.cmd(self.a,'cancel_spot_condition',id=plan['id'])
        self.assertEqual((self.row(plan)['reserved'],self.held()),('0',0))

    def test_maker_partial_fill_owns_group_and_releases_only_excess_then_can_cancel(self):
        plan=self.place(leg('maker',1950),leg('market',2100,2050))
        self.assertEqual(self.row(plan)['order']['timeInForce'],'POST_ONLY')
        self.assertEqual(self.held(),210)
        self.order(self.b,'sell','.04',1950)
        r=self.row(plan)
        self.assertEqual((r['winner'],r['state'],r['observedPrice'],r['reserved'],r['order']['filled']),
                         ('takeProfit','working','1950','117','0.04'))
        self.print_at(2070)
        self.assertEqual(self.row(plan)['observedSeq'],r['observedSeq'])
        self.f.cmd(self.a,'cancel_order',id=plan['makerId'])
        self.assertEqual((self.row(plan)['state'],self.held()),('cancelled',0))
        fills=self.f.api('/orders/receipt?order='+plan['makerId'],self.a)
        self.assertEqual([(x['price'],x['quantity']) for x in fills['items']],[('1950','0.04')])
        self.assertEqual(self.wallet(self.a,'spot'),4922)

    def test_trigger_retires_resting_sibling_and_uses_remaining_liquidity_at_real_print(self):
        plan=self.place(leg('maker',1950),leg('market',2060,2050))
        self.order(self.b,'sell','.05',2050)
        self.assertEqual(self.row(plan)['state'],'armed')
        self.order(self.c,'buy','.01',2050)
        r=self.row(plan)
        self.assertEqual((r['winner'],r['observedPrice'],r['state'],r['order']['filled'],r['order']['remaining']),
                         ('stopLoss','2050','cancelled','0.04','0.06'))
        self.assertEqual((self.held(),self.wallet(self.a,'spot')), (0,4918))
        self.assertEqual(self.f.api('/orders/receipt?order='+plan['makerId'],self.a)['detail']['state'],'cancelled')

    def test_atomic_replacement_retry_and_cancel_maker_from_regular_book(self):
        plan=self.place(leg('maker',1950),leg('limit',2110,2050))
        self.place(leg('maker',1940),leg('limit',2100,2050),qty='5',replace=plan['id'],want=422)
        self.assertEqual((self.row(plan)['state'],self.held()),('armed',211))
        idempotency=uuid.uuid4().hex
        replace=lambda:self.place(leg('maker',1940),leg('limit',2070,2040),replace=plan['id'],nonce=idempotency)
        with ThreadPoolExecutor(max_workers=3) as pool:
            replies=list(pool.map(lambda _:replace(),range(3)))
        self.assertTrue(all(x==replies[0] for x in replies))
        new=replies[0]
        self.assertEqual((new['replaces'],self.row(plan)['state'],self.row(new)['state'],self.held()),
                         (plan['id'],'cancelled','armed',207))
        oid=new['makerId']
        self.f.cmd(self.a,'amend_order',id=oid,symbol='ETH',wallet='spot',venue='spot',price='1930',
                   remaining='.09',expected=dict(revision='0',price='1940',quantity='.1',remaining='.1'),want=422)
        self.f.cmd(self.a,'cancel_order',id=oid)
        self.assertEqual((self.row(new)['state'],self.held()),('cancelled',0))

    def test_fok_rollback_preserves_oco_and_trigger_observations(self):
        maker=self.place(leg('maker',1970),leg('limit',2100,2050))
        observer=self.place(leg('market',1900,1970),None,side='buy',qty='.04')
        self.order(self.b,'buy','.1',1969)
        self.order(self.b,'sell','.13',1968,timeInForce='FOK')
        self.assertEqual((self.row(maker)['state'],self.row(observer)['state'],self.row(maker)['order']['filled']),
                         ('armed','armed','0'))
        self.assertEqual(self.held(),286)
        self.order(self.c,'sell','.1',1970,timeInForce='FOK')
        self.assertEqual(self.row(maker)['state'],'filled')
        self.assertEqual((self.row(observer)['state'],self.row(observer)['observedPrice'],self.held()),
                         ('expired','1970',0))

    def test_chronology_and_chained_prints_update_initial_taker_and_working_child(self):
        first=self.place(None,leg('limit',2060,2020))
        seed=self.place(None,leg('limit',2010,2030),qty='.04')
        self.order(self.b,'sell','.01',2020)
        self.order(self.b,'sell','.04',2030)
        self.order(self.c,'buy','.01',2020)
        winner=self.row(first);later=self.row(seed)
        self.assertEqual((winner['state'],winner['order']['filled'],later['state']),('working','0.04','working'))
        self.assertLess(int(winner['observedSeq']),int(later['observedSeq']))
        self.assertEqual((winner['observedPrice'],later['observedPrice']),('2020','2030'))
        self.order(self.c,'sell','.06',2060)
        self.assertEqual(self.row(first)['state'],'filled')
        # A resting remainder of the triggering order itself can be matched by a queued child.
        target=self.place(None,leg('limit',2000,2040),side='sell',qty='.05')
        self.order(self.b,'sell','.01',2040)
        ack=self.order(self.c,'buy','.06',2040)
        self.assertEqual((ack['state'],ack['filled'],self.row(target)['state']),('filled','0.06','filled'))

    def test_trigger_shortfall_and_ioc_fok_each_have_balanced_receipts(self):
        m=self.place(leg('maker',1950),leg('market',2020,2010))
        self.print_at(2010)
        r=self.row(m)
        self.assertEqual((r['state'],r['order'],r['observedPrice'],self.held()),('expired',None,'2010',0))
        self.assertIn('保护价',r['reason'])
        fok=self.place(leg('limit',1990,2000,'FOK'),None)
        self.print_at(2000)
        r=self.row(fok)
        self.assertEqual((r['state'],r['order']['timeInForce'],r['order']['filled'],self.held()),('expired','FOK','0',0))
        ioc=self.place(None,leg('limit',2020,2010,'IOC'))
        self.order(self.b,'sell','.04',2010)
        self.order(self.c,'buy','.01',2010)
        r=self.row(ioc)
        self.assertEqual((r['order']['timeInForce'],r['order']['filled'],r['state'],self.held()),('IOC','0.03','expired',0))

    def test_margin_shares_spot_trade_source_and_rechecks_risk_band_and_freeze(self):
        t,uid=self.fund('isolatedplan','margin:ETH')
        plan=self.place(leg('market',2350,2040),None,t=t,wallet='margin',side='sell')
        self.assertEqual(self.held('ETH',t,'margin:ETH'),Decimal('.1'))
        self.move(self.b,'futures',500,source='spot');self.move(self.c,'futures',500,source='spot')
        self.order(self.b,'sell','.01',2040,venue='perp');self.order(self.c,'buy','.01',2040,venue='perp')
        self.assertEqual(self.row(plan,t)['state'],'armed')
        self.print_at(2040)
        r=self.row(plan,t)
        self.assertEqual((r['state'],r['wallet'],r['observedPrice'],self.held('ETH',t,'margin:ETH')),('expired','margin:ETH','2040',0))
        self.assertIn('10%',r['reason'])
        dormant=self.place(None,leg('limit',1900,1930),side='sell',wallet='margin',t=t)
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=True,reason='条件单冻结回归')
        self.assertEqual((self.row(dormant,t)['state'],self.held('ETH',t,'margin:ETH')),('cancelled',0))
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=False,reason='解除本次测试冻结')

    def test_margin_liquidation_releases_collateral_before_forced_sale_and_keeps_spot_plan(self):
        self.credit(self.admin,1000)
        self.f.cmd(self.admin,'fund_pool',quantity='1000')
        self.move(self.a,'margin:ETH',1,'ETH',source='spot')
        self.f.cmd(self.a,'borrow',symbol='ETH',quantity='1000')
        self.move(self.a,'funding',1000,source='margin:ETH')
        isolated=self.place(leg('maker',2040),leg('limit',1900,1950),qty='1',side='sell',wallet='margin')
        independent=self.place(leg('limit',900,950),None,qty='.01')
        self.assertEqual(self.held('ETH',wallet='margin:ETH'),1)
        previous=self.f.prices['ETH']
        self.f.prices['ETH']=1050
        try:
            self.wait_for(lambda:self.f.api('/market?symbol=ETH')['mark']['price']=='1050')
            self.wait_for(lambda:self.row(isolated)['state']=='cancelled')
            self.order(self.c,'buy','1',1050)
            self.wait_for(lambda:self.me(self.a)['debt']=='0',25)
            r=self.row(isolated)
            self.assertEqual((r['winner'],r['reserved'],r['order']['state'],self.held('ETH',wallet='margin:ETH')),(None,'0','cancelled',0))
            self.assertEqual(self.row(independent)['state'],'armed')
        finally:
            self.f.prices['ETH']=previous
            self.wait_for(lambda:self.f.api('/market?symbol=ETH')['mark']['price']==str(previous))

    def test_private_paging_recovery_read_and_admin_scope_survive_restart(self):
        body=dict(kind='spot_condition',symbol='ETH',wallet='spot',side='sell',quantity='.1',
                  takeProfit=leg('limit',2070,2060),stopLoss=None)
        nonce=uuid.uuid4().hex
        original=self.f.api('/command',self.a,body,nonce)
        self.f.stop();self.f.start()
        self.assertEqual(self.f.api('/spot/conditions/receipt',self.a,body,nonce),dict(item=original,owner=self.uid))
        self.assertIsNone(self.f.api('/spot/conditions/receipt',self.b,body,nonce)['item'])
        self.f.api('/spot/conditions/receipt',self.a,{**body,'quantity':'.2'},nonce,want=422)
        self.f.api('/spot/conditions',self.a,device='123456789abcdef0123456789abcdef0',want=401)
        for t in (self.a,self.support):
            self.f.api('/spot/conditions?scope=platform',t,want=403)
        self.assertEqual(self.history(self.admin,scope='platform',id=original['id'])['items'][0]['owner'],self.uid)
        new=self.place(None,leg('limit',2020,2030))
        top=self.history(limit=1)
        self.assertEqual((top['items'][0]['id'],self.history(limit=1,before=top['next'])['items'][0]['id']),
                         (new['id'],original['id']))
        self.assertEqual(self.history(wallet='margin')['items'],[])
        with closing(sqlite3.connect(self.f.db)) as db:
            for name,expr in [('spot_plan_high','high_trigger<=?'),('spot_plan_low','low_trigger>=?')]:
                plan=db.execute("EXPLAIN QUERY PLAN SELECT seq FROM spot_plans WHERE state='armed' AND symbol=? AND "+expr,('ETH',200000000000)).fetchall()
                self.assertIn(name,str(plan))
