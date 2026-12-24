"""Trading API, exact collateral, retained FIFO, recovery and private chart receipts."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import sqlite3
import uuid
from threading import Barrier

from test_c2c_express import ExpressCase
from test_spot_conditions import leg


class ReductionCase(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a,self.uid,_=self.user('reduce-owner')
        self.b,self.bid,_=self.user('reduce-peer')
        self.c,self.cid,_=self.user('reduce-third')
        for t in (self.a,self.b,self.c):
            self.credit(t,6000);self.move(t,'spot',6000)
            self.credit(t,2,native=True);self.move(t,'spot',2,'ETH')
        self.print_at(2000)

    def print_at(self,price):
        self.order(self.b,'sell','.01',price)
        self.order(self.c,'buy','.01',price)

    def plan(self,take=None,stop=None,**kwargs):
        args=dict(symbol='ETH',wallet='spot',side='buy',quantity='.1',takeProfit=take,stopLoss=stop)
        return self.f.cmd(self.a,'spot_condition',**{**args,**kwargs})['id']

    def status(self,p):
        return self.f.api('/spot/conditions?id='+p,self.a)['items'][0]

    def reduce(self,p,left,expected=None,**kwargs):
        return self.f.cmd(self.a,'reduce_spot_condition',id=p,remaining=left,
                          expected=expected if expected is not None else self.status(p)['reductionTerms'],**kwargs)

    def read(self,p,token=None,query='',want=200):
        return self.f.api('/spot/conditions/'+p+'/reductions'+query,token or self.a,want=want)

    def audit(self,n):
        r=self.f.api('/spot/reductions/audit',self.admin)
        self.assertEqual((r['reductions'],r['mismatches']),(n,0),r)
        self.f.cli('audit-spot-reductions')

    def order_row(self,id,t=None):
        return self.f.api('/orders/receipt?order='+id,t or self.a)['detail']


class Reductions(ReductionCase):
    def test_linked_maker_keeps_fifo_and_partial_fill_preserves_executed_history(self):
        p=self.plan(leg('maker',1950),leg('limit',2100,2050))
        plan=self.status(p);maker=plan['makerId']
        follower=self.order(self.c,'buy','.1',1950)['id']
        def priority():
            with closing(sqlite3.connect(self.f.db)) as db:
                return db.execute('SELECT seq,queue_anchor,amend_seq FROM orders WHERE id=?',(maker,)).fetchone()
        original=priority()
        self.assertEqual(next(x for x in self.me(self.a)['orders'] if x['id']==maker)['condition_id'],p)
        first=self.reduce(p,'.07')
        self.assertEqual((first['released'],first['orderReleased'],first['conditionReleased'],first['reserved']),('63','58.5','4.5','147'))
        self.assertEqual((first['state'],first['orderId'],first['marketPrice'],priority()),('armed',maker,'2000',original))
        self.assertEqual(self.wallet(self.a,'spot',field='held'),147)
        self.assertEqual(self.status(p)['quantity'],'0.07')
        before=self.status(p)['reductionTerms']
        self.order(self.b,'sell','.04',1950)
        self.reduce(p,'.02',before,want=409)
        self.assertEqual((self.status(p)['state'],self.status(p)['winner'],self.order_row(follower,self.c)['remaining']),('working','takeProfit','0.1'))
        second=self.reduce(p,'.01')
        self.assertEqual((second['oldQuantity'],second['quantity'],second['filled'],second['released'],second['reserved']),('0.07','0.05','0.04','39','19.5'))
        self.assertEqual((second['orderId'],second['conditionReleased'],priority()),(maker,'0',original))
        self.order(self.b,'sell','.015',1950)
        self.assertEqual(self.status(p)['state'],'filled')
        self.assertEqual(self.order_row(follower,self.c)['remaining'],'0.095')
        self.assertEqual(self.wallet(self.a,'spot','ETH'),Decimal('2.05'))
        self.assertEqual(self.wallet(self.a,'spot',field='held'),0)
        r=self.read(p,query='?limit=1')
        self.assertEqual(r['items'],[second])
        self.assertEqual(self.read(p,query='?before='+r['next'])['items'],[first])
        self.assertEqual(self.read(p,query='?revision='+second['revision'])['items'],[second])
        self.assertGreaterEqual(second['atMs'],second['marketAt'])
        self.audit(2)

    def test_waiting_legs_trigger_only_the_reduced_size_and_replace_rejects_stale_edits(self):
        p=self.plan(leg('limit',1940,1950),leg('limit',2100,2050))
        prior=self.status(p)['reductionTerms']
        for invalid in ('0','.1','.1001','.0001','.01234'):self.reduce(p,invalid,prior,want=422)
        self.reduce(p,'.06',prior,price='2020',want=422)
        r=self.reduce(p,'.06')
        self.assertIsNone(r['orderId'])
        self.assertEqual((r['released'],r['orderReleased'],r['conditionReleased'],self.wallet(self.a,'spot',field='held')),('84','0','84',126))
        body=dict(symbol='ETH',wallet='spot',side='buy',quantity='.08',takeProfit=leg('maker',1950),stopLoss=leg('limit',2100,2080),replace=p)
        self.f.cmd(self.a,'spot_condition',**body,want=409)
        self.f.cmd(self.a,'spot_condition',**body,expectedSize=prior,want=409)
        self.order(self.b,'sell','.01',2050)
        self.order(self.b,'sell','.035',2060)
        self.order(self.c,'buy','.01',2050)
        work=self.status(p)
        self.assertEqual((work['winner'],work['order']['filled'],work['order']['remaining']),('stopLoss','0.035','0.025'))
        reduced=self.reduce(p,'.01')
        self.assertEqual((reduced['quantity'],reduced['filled'],reduced['reserved'],reduced['released']),('0.045','0.035','21','31.5'))
        self.f.cmd(self.a,'cancel_spot_condition',id=p)
        self.assertEqual(self.wallet(self.a,'spot',field='held'),0)
        self.assertEqual(self.wallet(self.a,'spot','ETH'),Decimal('2.035'))
        again=self.plan(leg('limit',1920,1940),leg('limit',2120,2090))
        self.reduce(again,'.08')
        replacement=self.f.cmd(self.a,'spot_condition',**{**body,'replace':again,'expectedSize':self.status(again)['reductionTerms']})
        self.assertEqual((self.status(again)['state'],self.status(replacement['id'])['reserved']),('cancelled','168'))
        self.audit(3)

    def test_prevented_quantity_and_real_fills_have_separate_accounting(self):
        p=self.plan(leg('maker',1950),leg('limit',2080,2100),selfTradePreventionMode='EXPIRE_TAKER')
        self.order(self.a,'sell','.04',1950,selfTradePreventionMode='DECREMENT')
        r=self.reduce(p,'.025')
        self.assertEqual((r['oldRemaining'],r['quantity'],r['filled'],r['prevented'],r['reserved']),('0.06','0.065','0','0.04','52'))
        self.order(self.b,'sell','.01',2100)
        self.order(self.c,'buy','.01',2100)
        plan=self.status(p)
        self.assertEqual((plan['state'],plan['winner'],plan['order']['remaining'],plan['reductionTerms']['prevented']),('working','stopLoss','0.025','0.04'))
        s=self.reduce(p,'.015')
        self.assertEqual((s['quantity'],s['released'],s['prevented']),('0.055','20.8','0.04'))
        self.order(self.b,'sell','.015',2080)
        self.assertEqual((self.status(p)['state'],self.wallet(self.a,'spot','ETH')),('filled',Decimal('2.015')))
        self.audit(2)

    def test_concurrent_retries_owner_scope_lost_reply_freeze_and_movement_audit(self):
        p=self.plan(leg('maker',1950),leg('market',2100,2050))
        terms=self.status(p)['reductionTerms']
        body=dict(kind='reduce_spot_condition',id=p,remaining='.07',expected=terms)
        nonce=uuid.uuid4().hex
        self.f.api('/command',self.b,body,nonce,want=404)
        self.f.api('/command',self.a,body,nonce,device='a'*64,want=401)
        with ThreadPoolExecutor(8) as ex:
            replies=list(ex.map(lambda _:self.f.api('/command',self.a,body,nonce),range(8)))
        self.assertTrue(all(r==replies[0] for r in replies))
        self.assertEqual(self.f.api('/spot/conditions/receipt',self.a,body,nonce)['item'],replies[0])
        self.assertIsNone(self.f.api('/spot/conditions/receipt',self.b,body,nonce)['item'])
        self.f.api('/spot/conditions/receipt',self.a,{**body,'remaining':'.06'},nonce,want=422)
        self.read(p,self.b,want=404);self.read(p,self.b,query='?scope=platform',want=403)
        self.read(p,self.support,query='?scope=platform',want=403)
        self.assertEqual(self.read(p,self.admin,query='?scope=platform')['owner'],self.uid)
        self.f.api('/spot/reductions/audit',self.a,want=403)
        now=self.status(p)['reductionTerms']
        with ThreadPoolExecutor(2) as ex:
            outcomes=list(ex.map(lambda left:self.reduce(p,left,now,want=(200,409)),('.06','.05')))
        self.assertEqual(sum('reference' in x for x in outcomes),1)
        before=self.status(p)['reductionTerms']
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=True,reason='账户管控回归')
        self.reduce(p,'.02',before,want=(403,422));self.assertEqual(self.status(p)['state'],'cancelled')
        self.assertEqual(self.wallet(self.a,'spot',field='held'),0)
        self.audit(2)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("UPDATE movements SET reason='test-mismatched-reason' WHERE ref=?",(replies[0]['reference'],))
        self.assertEqual(self.f.api('/spot/reductions/audit',self.admin)['mismatches'],1)

    def test_margin_sell_and_bulk_approval_excludes_conditions_changed_after_preview(self):
        self.move(self.a,'margin:ETH',1,'ETH',source='spot')
        p=self.plan(leg('maker',2050),leg('limit',1900,1950),side='sell',wallet='margin')
        fresh=lambda:self.f.api('/orders/cancel-all/quote',self.a,dict(wallet='margin:ETH',symbol='ETH',side='sell',category='conditions'))
        old=fresh()
        self.assertEqual(old['count'],1)
        q=self.reduce(p,'.08')
        self.assertEqual((q['asset'],q['released'],q['conditionReleased'],q['orderReleased']),('ETH','0.02','0','0.02'))
        closed=self.f.cmd(self.a,'cancel_all_orders',authorization=old['authorization'])
        self.assertEqual(closed['result']['count'],0)
        self.assertEqual(self.status(p)['state'],'armed')
        current=fresh()
        self.f.cmd(self.a,'cancel_all_orders',authorization=current['authorization'])
        self.assertEqual((self.status(p)['state'],self.wallet(self.a,'margin:ETH','ETH')),('cancelled',1))
        self.assertEqual(self.wallet(self.a,'margin:ETH','ETH','held'),0)
        self.f.cli('audit-cancel-orders');self.audit(1)

    def test_two_waiting_groups_keep_original_trigger_order_when_liquidity_is_limited(self):
        legs=(leg('limit',1940,1950),leg('limit',2070,2050))
        first=self.plan(*legs)
        later=self.plan(*legs)
        self.reduce(first,'.06')
        self.order(self.b,'sell','.01',2050)
        self.order(self.b,'sell','.08',2060)
        self.order(self.c,'buy','.01',2050)
        earlier,next_plan=self.status(first),self.status(later)
        self.assertEqual((earlier['observedSeq'],earlier['state'],earlier['order']['filled']),
                         (next_plan['observedSeq'],'filled','0.06'))
        self.assertEqual((next_plan['state'],next_plan['order']['filled'],next_plan['order']['remaining']),
                         ('working','0.02','0.08'))
        self.audit(1)

    def test_concurrent_fill_and_reduction_finishes_with_one_consistent_size(self):
        plan=self.plan(leg('maker',1950),leg('limit',2100,2050))
        initial=self.status(plan)['reductionTerms']
        start=Barrier(2)
        def reduce():
            start.wait()
            return self.reduce(plan,'.07',initial,want=(200,409))
        def fill():
            start.wait()
            return self.order(self.b,'sell','.04',1950)
        with ThreadPoolExecutor(2) as pool:
            reduction=pool.submit(reduce)
            trade=pool.submit(fill)
            approved='reference' in reduction.result()
            trade.result()
        state=self.status(plan)
        left='0.03' if approved else '0.06'
        self.assertEqual((state['state'],state['order']['filled'],state['order']['remaining']),('working','0.04',left))
        self.assertEqual(self.wallet(self.a,'spot',field='held'),Decimal(left)*1950)
        self.f.cmd(self.a,'cancel_spot_condition',id=plan)
        self.assertEqual((self.wallet(self.a,'spot',field='held'),self.wallet(self.a,'spot')), (0,5922))
        self.assertEqual(self.wallet(self.a,'spot','ETH'),Decimal('2.04'))
        self.audit(int(approved))

    def test_interrupted_ledger_write_rolls_back_book_and_plan_and_same_nonce_can_retry(self):
        plan=self.plan(leg('maker',1950),leg('limit',2100,2050))
        terms=self.status(plan)['reductionTerms']
        nonce=uuid.uuid4().hex
        body=dict(kind='reduce_spot_condition',id=plan,remaining='.06',expected=terms)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("""CREATE TRIGGER offline_reduction_ledger BEFORE INSERT ON movements
                WHEN NEW.reason='条件委托减量解冻' BEGIN SELECT RAISE(ABORT,'isolated write failure'); END""")
        self.f.api('/command',self.a,body,nonce,want=(422,500))
        self.assertEqual(self.status(plan)['reductionTerms'],terms)
        self.assertEqual(self.wallet(self.a,'spot',field='held'),210)
        self.assertIsNone(self.f.api('/spot/conditions/receipt',self.a,body,nonce)['item'])
        self.audit(0)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DROP TRIGGER offline_reduction_ledger')
        reply=self.f.api('/command',self.a,body,nonce)
        self.assertEqual((reply['released'],self.wallet(self.a,'spot',field='held')),('84',126))
        self.audit(1)

    def test_existing_armed_order_survives_schema_upgrade_and_receipt_survives_restart(self):
        plan=self.plan(leg('maker',1950),leg('limit',2100,2050))
        before=self.status(plan)
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DROP TABLE spot_condition_reductions')
            db.execute('DROP INDEX IF EXISTS spot_reduction_journal')
        self.f.start()
        self.assertEqual(self.status(plan),before)
        r=self.reduce(plan,'.07')
        self.f.stop();self.f.start()
        self.assertEqual(self.read(plan,query='?revision='+r['revision'])['items'],[r])
        self.assertEqual((self.status(plan)['order']['id'],self.wallet(self.a,'spot',field='held')),
                         (before['makerId'],147))
        self.audit(1)

    def test_audit_checks_live_book_reserve_in_addition_to_historical_movements(self):
        p=self.plan(leg('maker',1950),leg('limit',2100,2050))
        r=self.reduce(p,'.07')
        check=lambda:self.f.api('/spot/reductions/audit',self.admin)
        self.assertEqual((check()['activePlans'],check()['activeMismatches']),(1,0))
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE orders SET reserve=reserve-1 WHERE id=?',(r['orderId'],))
        self.assertEqual((check()['mismatches'],check()['activeMismatches']),(1,1))
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE orders SET reserve=reserve+1 WHERE id=?',(r['orderId'],))
        self.order(self.b,'sell','.07',1950)
        self.assertEqual((check()['activePlans'],check()['mismatches']),(0,0))

    def test_account_snapshot_keeps_old_resting_orders_and_exactly_the_newest_closed_orders(self):
        plan=self.plan(leg('maker',1950),leg('limit',2100,2050))
        maker=self.status(plan)['makerId']
        regular=self.order(self.a,'buy','.01',1830)['id']
        other=self.order(self.c,'buy','.01',1800)['id']
        archive=[str(uuid.uuid4()) for _ in range(175)]
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.executemany("""INSERT INTO orders(id,uid,venue,symbol,wallet,side,kind,price,quantity,remaining,reserve,lev,intent,state,created)
                VALUES(?,?,'spot','ETH','spot','buy','limit',180000000000,1000000,1000000,0,1,'open','cancelled',1)""",
                ((oid,self.uid) for oid in archive))
        def snapshot():
            return [(o['id'],o['condition_id']) for o in self.me(self.a)['orders']]
        expected=[(oid,None) for oid in reversed(archive[-150:])]+[(regular,None),(maker,plan)]
        self.assertEqual(snapshot(),expected)
        self.reduce(plan,'.07')
        self.order(self.b,'sell','.04',1950)
        self.assertEqual(snapshot(),expected)
        self.f.cmd(self.a,'cancel_spot_condition',id=plan)
        self.assertEqual(snapshot(),expected[:-1])
        self.assertNotIn(other,dict(snapshot()))
        self.audit(1)
