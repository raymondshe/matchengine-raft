"""Reduce-only trailing stops driven by authenticated orders, actual fills and accepted marks."""
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal

from fixture import Instance
from test_platform import PlatformCase


class TrailingStops(PlatformCase):
    sandbox = True

    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance(sandbox=True).__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.admin = self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        self.support = self.f.api('/login',data=self.f.staff['客服坐席'])['token']
        self.long,self.short,self.a,self.b = [self.trader(n) for n in ('long','short','flow-a','flow-b')]
        self.place(self.long,'buy','2',100)
        self.place(self.short,'sell','2',100)
        self.lot = self.f.api('/positions/risk?symbol=SOLUSDT',self.long)['selected']['id']

    def trader(self,label):
        t=self.user('trail-'+label)[0]
        self.f.cmd(t,'sandbox_fund')
        self.move(t,'futures',900)
        return t

    def place(self,t,side,size,price,**fields):
        return self.order(t,side,size,price,sym='SOL',venue='perp',leverage=5,**fields)

    def print_at(self,price):
        self.place(self.a,'buy','.1',price)
        return self.place(self.b,'sell','.1',price)

    def sample(self,price):
        self.f.stop()
        self.f.prices['SOL']=str(price)
        self.f.start()
        self.wait_for(lambda:self.risk(self.long)['mark']['price']==str(price))

    def risk(self,t):
        return self.f.api('/positions/risk?symbol=SOLUSDT&selected='+self.lot,t)

    def terms(self,**args):
        return dict(dict(kind='position_exit',strategy='trailing',contract=self.lot,symbol='SOL',
                         workingType='contract',sizeMode='all',callbackRate='2',expectedLatest=None),**args)

    def trail(self,t,**args):
        return self.f.cmd(t,**self.terms(**args))

    def record(self,t):
        return self.risk(t)['trailingPlan']

    def test_explicit_activation_high_water_partial_close_and_immutable_receipt(self):
        self.place(self.long,'sell','.5',108,intent='close',contract=self.lot)
        self.trail(self.long,activationPrice='104')
        self.print_at('103.99')
        self.assertIsNone(self.record(self.long)['trailing']['activatedMs'])
        self.print_at('104.60')
        initial=self.record(self.long)['trailing']
        self.assertEqual((initial['activatedPrice'],initial['extreme'],initial['stopPrice']),('104.6','104.6','102.508'))
        self.print_at('107')
        self.f.stop();self.f.start()
        self.print_at('104.87')
        pending=self.record(self.long)
        self.assertEqual((pending['state'],pending['trailing']['extreme'],pending['trailing']['stopPrice']),('armed','107','104.86'))
        self.place(self.a,'buy','.6',104)
        self.print_at('104.86')
        final=self.record(self.long)
        self.assertEqual((final['leg'],final['observedPrice'],final['trailing']['extreme'],final['trailing']['stopPrice']),
                         ('trailingStop','104.86','107','104.86'))
        self.assertEqual((final['order']['state'],final['order']['quantity'],final['order']['filled'],final['order']['remaining']),
                         ('cancelled','1.5','0.6','0.9'))
        fill=self.f.api('/positions/exits/fills?plan='+final['id'],self.long)['items'][0]
        self.assertEqual((fill['price'],fill['quantity']),('104','0.6'))
        route='/positions/exits/fills?plan='+final['id']+'&scope=platform'
        self.assertEqual(self.f.api(route,self.admin)['items'],[fill])
        for token in (self.long,self.short,self.support):self.f.api(route,token,want=403)
        self.assertEqual(self.risk(self.long)['selected']['closeable'],'0.9')
        self.assertEqual(self.wallet(self.long,'futures'),Decimal('874.4'))
        self.print_at('109')
        self.assertEqual(self.record(self.long),final)

    def test_short_mark_trough_uses_ceil_atomic_price_and_actual_mark_source(self):
        self.trail(self.short,activationPrice='99',callbackRate='1.25',workingType='mark',sizeMode='fixed',quantity='.4')
        self.print_at(98)
        self.assertIsNone(self.record(self.short)['trailing']['extreme'])
        self.sample('98.00000001')
        t=self.record(self.short)['trailing']
        self.assertEqual((t['extreme'],t['stopPrice'],t['activatedSeq']),('98.00000001','99.22500002',None))
        self.sample('99.22500001')
        self.assertEqual(self.record(self.short)['state'],'armed')
        self.place(self.b,'sell','.4',99)
        self.sample('99.22500002')
        p=self.record(self.short)
        self.assertEqual((p['state'],p['observedPrice'],p['observedSeq'],p['order']['filled'],p['order']['lastFillPrice']),
                         ('triggered','99.22500002',None,'0.4','99'))
        self.assertEqual(self.risk(self.short)['selected']['quantity'],'1.6')

    def test_rollover_merged_tracks_keep_each_accounts_start_and_final_price(self):
        first=self.trail(self.long,callbackRate='5')
        self.print_at(104)
        self.print_at(102)
        lot2=self.f.api('/positions/risk?symbol=SOLUSDT',self.a)['selected']['id']
        self.trail(self.a,contract=lot2,callbackRate='5')
        def bands():
            with closing(sqlite3.connect(self.f.db)) as db:
                return db.execute('SELECT extreme FROM trailing_bands ORDER BY extreme').fetchall()
        self.assertEqual(len(bands()),2)
        self.print_at(105)
        self.assertEqual(bands(),[(105*10**8,)])
        self.f.cmd(self.long,'cancel_position_exit',id=first['id'])
        self.print_at(106)
        left=self.record(self.long)
        self.assertEqual((left['state'],left['trailing']['activatedPrice'],left['trailing']['extreme']),('cancelled','100','105'))
        second=self.f.api('/positions/exits?strategy=trailing',self.a)['items'][0]
        self.assertEqual((second['state'],second['trailing']['activatedPrice'],second['trailing']['extreme']),('armed','102','106'))
        self.f.cmd(self.a,'cancel_position_exit',id=second['id'])
        self.assertEqual(bands(),[])

    def test_fixed_and_trailing_can_coexist_trigger_in_placement_order_and_do_not_reverse(self):
        first=self.trail(self.long,sizeMode='fixed',quantity='.5',callbackRate='2')
        fixed=self.f.cmd(self.long,'position_exit',symbol='SOL',contract=self.lot,workingType='contract',sizeMode='all',
                         stopLoss={'execution':'limit','trigger':'98','price':'97.5','timeInForce':'IOC'})
        self.assertEqual(self.risk(self.long)['exitPlan']['id'],fixed['id'])
        self.assertEqual([r['id'] for r in self.f.api('/positions/exits',self.long)['items']],[fixed['id']])
        self.place(self.a,'buy','.7','97.5')
        self.print_at(98)
        trail=self.record(self.long); stop=self.risk(self.long)['exitPlan']
        self.assertEqual((trail['id'],trail['order']['filled'],stop['order']['filled']),(first['id'],'0.5','0.2'))
        self.assertEqual(self.risk(self.long)['selected']['quantity'],'1.3')
        self.assertEqual(self.f.api('/positions/exits?strategy=all',self.long)['items'],[stop,trail])

    def test_invalid_stale_replaced_concurrent_requests_devices_and_staff_scope(self):
        for field in [dict(callbackRate=x) for x in ['0','0.09','20.01','1.001','1e0']] + [
            dict(activationPrice='100'),dict(activationPrice='99'),dict(activationPrice='101.001'),
            dict(strategy='fixed'),dict(workingType='spot'),dict(sizeMode='fixed',quantity='2.0001'),
            dict(takeProfit={'execution':'market','trigger':'103'})]:
            self.f.cmd(self.long,**self.terms(**field),want=422)
        nonce=uuid.uuid4().hex;body=self.terms(callbackRate='20')
        with ThreadPoolExecutor(6) as pool: receipts=list(pool.map(lambda _:self.f.cmd(self.long,nonce=nonce,**body),range(6)))
        self.assertEqual(len({r['id'] for r in receipts}),1)
        old=receipts[0]['id'];lookup='/positions/exits/receipt'
        self.assertEqual(self.f.api(lookup,self.long,body,nonce)['item'],receipts[0])
        self.assertIsNone(self.f.api(lookup,self.short,body,nonce)['item'])
        self.f.api(lookup,self.long,body,nonce,device=uuid.uuid4().hex*2,want=401)
        self.f.api(lookup,self.long,{**body,'callbackRate':'19'},nonce,want=422)
        self.f.cmd(self.long,**self.terms(),want=422)
        self.f.cmd(self.short,**self.terms(activationPrice='101'),want=422)
        self.f.cmd(self.a,**self.terms(),want=422)
        fresh=self.trail(self.long,callbackRate='0.1',replace=old,expectedLatest=old)
        self.assertEqual(self.f.cmd(self.long,nonce=nonce,**body)['id'],old)
        self.assertEqual(self.record(self.long)['id'],fresh['id'])
        platform='/positions/exits?strategy=trailing&scope=platform&limit=1'
        for t in (self.support,self.long):self.f.api(platform,t,want=403)
        p=self.f.api(platform,self.admin)
        self.assertEqual((p['items'][0]['id'],p['next']),(fresh['id'],fresh['id']))
        self.assertEqual(self.f.api(platform+'&before='+p['next'],self.admin)['items'][0]['state'],'replaced')
        self.f.api('/positions/exits?strategy=all&before='+old,self.short,want=422)

    def test_restriction_manual_close_and_no_liquidity_release_only_once(self):
        self.trail(self.short,callbackRate='1',activationPrice='98')
        uid=self.me(self.short)['user']['id']
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=True,reason='测试限仓')
        r=self.record(self.short)
        self.assertEqual((r['state'],r['trailing']['activatedMs'],r['trailing']['extreme']),('cancelled',None,None))
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=False,reason='恢复')
        self.trail(self.long)
        self.print_at(98)
        p=self.record(self.long)
        self.assertEqual((p['state'],p['leg'],p['order'],p['observedPrice']),('expired','trailingStop',None,'98'))
        self.assertEqual(self.risk(self.long)['selected']['quantity'],'2')
        self.trail(self.long,expectedLatest=p['id'])
        self.place(self.long,'sell','2',100,intent='close',contract=self.lot)
        self.place(self.short,'buy','2',100,intent='close',contract=self.lot)
        final=self.record(self.long)
        self.assertEqual((final['state'],final['reason'],final['trailing']['extreme']),('expired','原仓位已结算','98'))
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT COUNT(*) FROM trailing_bands').fetchone(),(0,))
            self.assertFalse(db.execute('PRAGMA foreign_key_check').fetchone())

    def test_older_mark_never_activates_and_liquidation_precedes_stop(self):
        self.trail(self.long,workingType='mark',callbackRate='1')
        original=self.record(self.long)
        self.f.stop()
        self.f.prices['SOL']='109'
        self.f.mark_times['SOL']=original['trailing']['referenceMs']-1
        count=self.f.perp_mark_requests
        self.f.start()
        self.wait_for(lambda:self.f.perp_mark_requests>count)
        self.assertEqual(self.record(self.long),original)
        self.f.mark_times.pop('SOL')
        self.sample(80)
        final=self.record(self.long)
        self.assertEqual((final['state'],final['reason'],final['order'],final['leg'],final['trailing']['extreme']),
                         ('expired','原仓位已结算',None,None,'100'))
        self.assertIsNone(self.risk(self.long)['selected'])

    def test_interrupted_fill_restores_order_band_and_cash_until_same_request_commits(self):
        self.trail(self.long,callbackRate='2',sizeMode='fixed',quantity='.5')
        self.print_at(105)
        self.place(self.a,'buy','.5','102')
        self.place(self.a,'buy','.1','102.90')
        before=self.record(self.long)
        nonce=uuid.uuid4().hex
        def snapshot(db):
            return [db.execute('SELECT * FROM '+table+' ORDER BY 1').fetchall() for table in
                    ('trailing_terms','trailing_bands','wallets','movements','orders','fills','contracts','exit_plans')]
        with closing(sqlite3.connect(self.f.db)) as db,db:
            initial=snapshot(db)
            db.execute("CREATE TRIGGER test_stop_unavailable BEFORE INSERT ON orders WHEN NEW.intent='close' BEGIN SELECT RAISE(ABORT,'fixture write interrupted'); END")
        self.place(self.b,'sell','.1','102.90',nonce=nonce,want=500)
        self.assertEqual(self.record(self.long),before)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            self.assertEqual(snapshot(db),initial)
            db.execute('DROP TRIGGER test_stop_unavailable')
        ack=self.place(self.b,'sell','.1','102.90',nonce=nonce)
        self.assertEqual(self.place(self.b,'sell','.1','102.90',nonce=nonce),ack)
        p=self.record(self.long)
        self.assertEqual((p['state'],p['observedPrice'],p['order']['filled']),('triggered','102.9','0.5'))

    def test_migration_preserves_armed_and_terminal_fixed_plans_and_account_revisions(self):
        def fixed(side,policy):
            return self.f.cmd(side,'position_exit',symbol='SOL',contract=self.lot,workingType='contract',sizeMode='all',
                              stopLoss={'trigger':'99' if side==self.long else '101','execution':'limit','price':'99','timeInForce':policy})['id']
        self.f.cmd(self.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=10,takerPpm=20,expected='0')
        old=fixed(self.short,'GTC'); self.f.cmd(self.short,'cancel_position_exit',id=old)
        current=fixed(self.long,'IOC')
        for has_policy in (True,False):
            self.f.stop()
            with closing(sqlite3.connect(self.f.db)) as db,db:
                db.executescript('DROP TRIGGER position_exit_closed; DROP TRIGGER position_exit_restricted; DROP TABLE trailing_terms; DROP TABLE trailing_bands;')
                columns=[x[1] for x in db.execute('PRAGMA table_info(exit_plans)') if x[1]!='strategy' and (has_policy or x[1] not in ('high_tif','low_tif'))]
                names=','.join(columns)
                records=db.execute('SELECT '+names+' FROM exit_plans ORDER BY seq').fetchall()
                version=db.execute('SELECT * FROM account_chart_versions ORDER BY 1,2,3').fetchall()
                db.execute('CREATE TABLE previous_plans AS SELECT '+names+' FROM exit_plans')
                # Reconstruct the historical table while keeping later dependent views
                # in place. Startup must rebind them to the migrated table atomically.
                db.executescript('PRAGMA legacy_alter_table=ON; DROP TABLE exit_plans; ALTER TABLE previous_plans RENAME TO exit_plans; CREATE UNIQUE INDEX exit_active ON exit_plans(uid,contract_id) WHERE state=\'armed\';')
            self.f.start()
            with closing(sqlite3.connect(self.f.db)) as db:
                self.assertEqual(db.execute('SELECT '+names+' FROM exit_plans ORDER BY seq').fetchall(),records)
                self.assertEqual(db.execute('SELECT * FROM account_chart_versions ORDER BY 1,2,3').fetchall(),version)
                self.assertFalse(db.execute('PRAGMA foreign_key_check').fetchone())
                for table in ('exit_coverage','trade_exit_plan_fees','perp_adl_plan_returns'):
                    targets={x[2] for x in db.execute('PRAGMA foreign_key_list('+table+')')}
                    self.assertIn('exit_plans',targets)
                self.assertEqual(db.execute('SELECT COUNT(*) FROM trade_exit_plan_fees').fetchone()[0],2)
            self.assertEqual(self.risk(self.long)['exitPlan']['stopLoss']['timeInForce'],'IOC' if has_policy else 'GTC')
            self.assertEqual(self.risk(self.short)['exitPlan']['state'],'cancelled')
        self.trail(self.long,callbackRate='2',followPosition=True)
        self.assertTrue(self.risk(self.long)['trailingPlan']['coverage'])
        self.f.cli('audit-exit-coverage')
        self.assertEqual(self.risk(self.long)['exitPlan']['id'],current)
        self.assertEqual(self.record(self.long)['state'],'armed')
