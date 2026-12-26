"""Risk-triggered book fills, paired residuals, and funded USDT loss coverage."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import json
import sqlite3
import uuid
from fixture import Instance
from test_platform import PlatformCase


class FuturesInsurance(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.admin = self.f.api('/login', data=self.f.staff['平台管理员'])['token']
        self.support = self.f.api('/login', data=self.f.staff['客服坐席'])['token']

    def funded(self, label):
        token, uid, _ = self.user(label)
        self.credit(token, 3000)
        self.move(token, 'futures', 3000)
        return token, uid

    def capital(self, quantity, symbol='SOL', **kwargs):
        return self.f.cmd(self.admin, 'fund_insurance', quantity=quantity, symbol=symbol, **kwargs)

    def orders(self, token, side, quantity, price, leverage=10):
        return self.order(token, side, quantity, price, venue='perp', sym='SOL', leverage=leverage)

    def actors(self):
        long, buyer = self.funded('long')
        short, seller = self.funded('short')
        maker, _ = self.funded('market')
        self.orders(long, 'buy', '2', 100)
        self.orders(short, 'sell', '2', 100)
        self.lot = self.f.api('/positions/risk?symbol=SOLUSDT', long)['selected']['id']
        return long, buyer, short, seller, maker

    def history(self, token, suffix=''):
        return self.f.api('/positions/liquidations'+suffix, token)['items']

    def stage(self, mark):
        self.f.prices['SOL'] = mark
        self.wait_for(lambda:self.f.api('/market?venue=perp&symbol=SOL')['mark']['price']==str(mark))

    def meet(self, token, mark):
        self.f.prices['SOL'] = mark
        def settled():
            market = self.f.api('/market?venue=perp&symbol=SOL')
            run = market.get('riskSettlement') or {}
            return (market['mark']['price'] == str(mark) and run.get('stage', 'done') == 'done'
                    and not run.get('waitingSamples') and self.history(token))
        # A booked fill can be visible before the risk worker processes its price triggers.
        self.wait_for(settled)
        return self.history(token)

    def inspect(self):
        doc = self.f.api('/insurance/audit', self.admin)
        self.assertEqual(doc['mismatches'], 0, doc)
        self.f.cli('audit-insurance')
        return doc

    def test_capital_is_real_idempotent_admin_money_and_public_pages_hide_identity(self):
        customer, _, _ = self.user('viewer')
        for token in (customer, self.support):
            self.f.cmd(token, 'fund_insurance', symbol='BTC', quantity='1', want=403)
            self.f.api('/insurance/audit', token, want=403)
        self.capital('1', want=422)
        self.credit(self.admin, 12)
        key = uuid.uuid4().hex
        with ThreadPoolExecutor(5) as pool:
            refs = list(pool.map(lambda _:self.capital('7.25','BTC', nonce=key)['id'],range(5)))
        self.assertEqual(len(set(refs)),1)
        self.capital('2.75','ETH')
        self.assertEqual(self.wallet(self.admin), Decimal('2'))
        for symbol in ('BTC','ETH','BNB'):
            base='/insurance/fund?symbol='+symbol+'&limit=1'
            data=self.f.api(base)
            self.assertEqual((data['symbols'], data['balance']), (['BTC','ETH','BNB'],'10'))
            self.assertEqual(self.f.api(base+'&before='+data['next'])['items'][0]['amount'],'7.25')
            public=json.dumps(data)
            self.assertNotIn(self.me(self.admin)['user']['id'],public)
            self.assertNotIn(refs[0],public)
        self.assertEqual(self.f.api('/insurance/fund?symbol=SOL')['balance'],'0')
        self.f.api('/positions/liquidations?scope=platform', customer, want=403)
        self.f.api('/positions/liquidations', want=401)
        self.f.api('/insurance/fund?symbol=BTC&limit=101', want=422)
        self.inspect()

    def test_partial_force_orders_hit_price_time_priority_then_fund_only_available_gap(self):
        self.credit(self.admin, 5)
        self.capital('5')
        long, buyer, short, seller, maker = self.actors()
        self.stage(105)
        self.orders(short,'sell','.5',111)  # Ineligible own quote.
        first=self.orders(maker,'sell','.5',112)['id']
        second=self.orders(maker,'sell','.5',113)['id']
        far=self.orders(maker,'sell','.5',114.5)['id']
        mine=list(reversed(self.meet(long,114)))
        self.assertEqual([(r['route'],r['quantity'],r['exit'],r['covered'],r['uncovered']) for r in mine],
            [('book','0.5','112','1','0'),('book','0.5','113','1.5','0'),('paired','0.625','114','2.5','0'),('adl','0.375','110','0','0')])
        self.assertEqual([r['realized'] for r in mine],['6','6.5','8.75','3.75'])
        self.assertEqual({r['affectedSide'] for r in mine},{'short'})
        self.assertEqual({r['origin'] for r in mine},{self.lot})
        self.assertTrue(all(r['myCredit']=='0' for r in self.history(short)))
        self.assertEqual(self.wallet(long,'futures'),Decimal(3005))
        pnl=self.f.api('/positions/pnl',long)['totals']
        self.assertEqual((pnl['settled'],pnl['insurance'],pnl['pnl'],pnl['closing']),('20','5','25','3025'))
        self.assertEqual(self.f.api('/positions/pnl',short)['totals']['pnl'],'-20')
        self.assertEqual(self.wallet(long,'futures',field='held'),Decimal(20))
        self.assertEqual(self.wallet(short,'futures'),Decimal('2980'))
        self.assertEqual(self.wallet(short,'futures',field='held'),0)
        self.assertTrue(all(r['releasedOrderMargin']=='5.55' and r['cancelledOpenOrders']==1 for r in self.history(short)))
        self.assertNotIn('releasedOrderMargin',mine[0])
        self.assertEqual(self.history(maker),[])
        self.assertTrue({buyer,seller}.isdisjoint(v for r in mine for v in r.values() if isinstance(v,str)))
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT sell FROM fills WHERE seq IN(SELECT fill_seq FROM perp_liquidations) ORDER BY seq").fetchall(),[(first,),(second,)])
            self.assertEqual(db.execute('SELECT state FROM orders WHERE id=?',(far,)).fetchone()[0],'open')
        self.assertEqual(self.history(maker,'?id='+self.lot),[])
        key={'type':'liquidation','id':self.lot}
        self.f.api('/tickets/receipt',maker,key,want=422)
        self.assertEqual(self.f.api('/tickets/records?type=liquidation&reference='+self.lot,long)['items'][0]['key'],key)
        receipt=self.f.api('/tickets/receipt',long,key)
        self.assertIn('1.5',json.dumps(receipt))
        case=self.f.cmd(long,'ticket',receipt=key,body='请核对本笔穿仓差额')
        self.assertTrue(case['id'])
        self.f.api('/positions/liquidations?scope=platform',self.support,want=403)
        staff=self.history(self.admin,'?scope=platform')
        self.assertEqual(staff[0]['buyer'],buyer)
        self.assertEqual(self.f.api('/insurance/fund?symbol=SOL')['balance'],'0')
        self.f.stop();self.f.start()
        self.assertEqual(self.history(long),list(reversed(mine)))
        audit=self.inspect()
        self.assertEqual((audit['receipts'],audit['bookExecutions'],audit['covered'],audit['uncovered']),(4,2,'5','0'))
        self.f.api('/positions/liquidations?before=0',long,want=422)

    def test_thin_book_and_wrong_pool_do_not_create_a_fill_or_new_money(self):
        self.credit(self.admin,80);self.capital('80','BNB')
        long,_,short,_,maker=self.actors()
        self.stage(95)
        self.orders(maker,'buy','.5',85.5)
        result=self.meet(short,86)[0]
        self.assertEqual((result['route'],result['affectedSide'],result['mark'],result['exit']),('adl','long','86','90'))
        self.assertEqual((result['covered'],result['gap'],result['uncovered'],result['myCredit'],result['fillSeq']),('0','8','0','0',None))
        self.assertEqual(self.wallet(short,'futures'),Decimal(3020))
        self.assertEqual(self.wallet(long,'futures'),Decimal(2980))
        self.assertEqual(self.f.api('/insurance/fund?symbol=ETH')['balance'],'80')
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT COUNT(*) FROM fills').fetchone()[0],1)
        self.inspect()

    def test_book_evidence_and_ledger_discrepancies_are_detected_independently(self):
        self.credit(self.admin,10);self.capital('10')
        long,_,short,_,maker=self.actors()
        self.stage(95)
        self.orders(maker,'buy','2',87)
        row=self.meet(short,86)[0]
        self.assertEqual((row['route'],row['covered'],row['realized']),('book','6','26'))
        self.inspect()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("DELETE FROM audit WHERE action='fund_insurance'")
            db.execute("UPDATE perp_liquidations SET mark=93 WHERE contract=?",(row['id'],))
            db.execute("UPDATE movements SET free_after=free_after+1 WHERE reason='合约保险基金赔付'")
        audit=self.f.api('/insurance/audit',self.admin)
        self.assertGreaterEqual(audit['mismatches'],2)
        self.assertIn('注资授权或赔付关联仓位',{r['issue'] for r in audit['issues']})
        self.assertIn('基金双边流水',{r['issue'] for r in audit['issues']})

    def test_legacy_liquidation_reopens_with_original_precision_and_no_synthetic_fund_entry(self):
        long,_,short,_,_=self.actors()
        old=self.meet(short,86)[0]
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            # Rebuild from the schema that actually predated liquidation receipts.
            db.execute("UPDATE movements SET ref=? WHERE ref=(SELECT journal FROM perp_liquidations WHERE contract=?)",(old['id'],old['id']))
            db.execute("UPDATE contracts SET exit=? WHERE id=?",(86*10**8,old['id']))
            db.executescript("DROP VIEW perp_liquidation_owners;DROP TABLE perp_adl_sweeps;DROP TABLE perp_adl_order_returns;DROP TABLE perp_adl_plan_returns;DROP TRIGGER perp_adl_forget;DROP TRIGGER perp_adl_revalue;DROP TABLE perp_adl_executions;DROP TABLE perp_adl_rank;DROP TABLE perp_adl_dirty;DROP TABLE perp_adl_books;")
            db.executescript('DROP TRIGGER perp_risk_link_refund; DROP TABLE perp_risk_order_returns; DROP TRIGGER perp_risk_changed_lot; DROP TRIGGER perp_risk_link_receipt; DROP VIEW perp_busy_markets; DROP TABLE perp_risk_waiting_marks; DROP TABLE perp_risk_receipts; DROP TABLE perp_risk_lots; DROP TABLE perp_risk_events; DROP TABLE perp_risk_runs; DROP TABLE perp_liquidations;')
        self.f.start()
        row=self.history(short)[0]
        self.assertEqual((row['id'],row['route'],row['gap'],row['covered'],row['markMs']), (old['id'],'legacy','8','0',None))
        self.assertEqual(self.inspect()['fundEntries'],0)

    def test_failure_posting_insurance_rolls_back_the_entire_sample_acceptance(self):
        self.credit(self.admin,10);self.capital('10')
        long,_,short,_,maker=self.actors()
        self.stage(95);bid=self.orders(maker,'buy','2',87)['id']
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("CREATE TRIGGER fixture_unavailable_credit BEFORE INSERT ON movements WHEN NEW.reason='强平保险基金到账' BEGIN SELECT RAISE(ABORT,'fixture ledger unavailable'); END")
        self.f.prices['SOL']=86
        start=self.f.perp_mark_requests
        self.wait_for(lambda:self.f.perp_mark_requests>=start+2,36)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            self.assertEqual(db.execute("SELECT state FROM contracts WHERE id=?",(self.lot,)).fetchone()[0],'open')
            self.assertEqual(db.execute("SELECT state,remaining FROM orders WHERE id=?",(bid,)).fetchone(),('open',2*10**8))
            self.assertEqual(db.execute("SELECT COUNT(*) FROM fills WHERE buy=?",(bid,)).fetchone()[0],0)
            self.assertEqual(db.execute("SELECT COUNT(*) FROM perp_liquidations").fetchone()[0],0)
            self.assertEqual(db.execute("SELECT COUNT(*) FROM mark_samples WHERE symbol='SOL' AND price=?",(86*10**8,)).fetchone()[0],0)
            sample=db.execute("SELECT MIN(observed_ms) FROM perp_risk_waiting_marks WHERE symbol='SOL' AND price=?",(86*10**8,)).fetchone()[0]
            self.assertIsNotNone(sample)
        self.assertEqual(self.f.api('/insurance/fund?symbol=SOL')['balance'],'10')
        self.f.prices['SOL']=95
        self.f.prices['ETH']=2001
        self.wait_for(lambda:self.f.api('/market?venue=perp&symbol=ETH')['mark']['price']=='2001')
        held=self.f.api('/market?venue=perp&symbol=SOL')
        self.assertEqual(held['mark']['price'],'95')
        self.assertGreater(held['riskAdmission']['pending'],0)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("DROP TRIGGER fixture_unavailable_credit")
        self.wait_for(lambda:self.history(short))
        row=self.history(short)[0]
        self.assertEqual((row['myCredit'],row['mark'],row['markMs']),('6','86',sample))
        self.assertEqual(self.inspect()['receipts'],1)

    def test_trade_price_condition_consumes_only_real_forced_prints(self):
        long,_,short,_,maker=self.actors()
        a,_=self.funded('healthy-long');b,_=self.funded('healthy-short')
        self.orders(a,'buy','1',100,2);self.orders(b,'sell','1',100,2)
        healthy=self.f.api('/positions/risk?symbol=SOLUSDT',a)['selected']['id']
        self.orders(a,'buy','1',100,2);self.orders(b,'sell','1',100,2)
        second=next(r['id'] for r in self.f.api('/positions/risk?symbol=SOLUSDT',a)['positions'] if r['id']!=healthy)
        def on_trade(contract,price):
            return self.f.cmd(a,'position_exit',symbol='SOL',contract=contract,
                takeProfit={'trigger':str(price),'execution':'limit','price':'114'},
                stopLoss=None,workingType='contract',sizeMode='fixed',quantity='0.1')['id']
        first=on_trade(healthy,111);later=on_trade(second,113.5)
        self.credit(self.admin,1);self.capital('1')
        self.stage(105);self.orders(maker,'sell','0.5',112)
        rows=self.meet(long,114)
        fill=next(r for r in rows if r['route']=='book')
        with closing(sqlite3.connect(self.f.db)) as db:
            fired=db.execute('SELECT state,observed_price,observed_seq FROM exit_plans WHERE id=?',(first,)).fetchone()
            self.assertEqual(fired,('triggered',112*10**8,int(fill['fillSeq'])))
            self.assertEqual(db.execute('SELECT state FROM exit_plans WHERE id=?',(later,)).fetchone()[0],'armed')
        self.inspect()

    def test_ranked_separate_counterparty_closes_and_both_passive_legs_carry(self):
        long,buyer=self.funded('passive-long')
        short,seller=self.funded('distressed-short')
        winner,win_id=self.funded('priority-long')
        passive,pass_id=self.funded('passive-short')
        outsider,_,_=self.user('outside')
        self.orders(long,'buy','2',100,2);self.orders(short,'sell','2',100,10)
        self.orders(winner,'buy','.75',100,10);self.orders(passive,'sell','.75',100,2)
        original=self.f.api('/positions/risk?symbol=SOLUSDT',short)['selected']['id']
        candidate=self.f.api('/positions/risk?symbol=SOLUSDT',winner)['selected']['id']
        def protect(owner,lot,trigger):
            return self.f.cmd(owner,'position_exit',symbol='SOL',contract=lot,workingType='mark',sizeMode='all',
                              followPosition=True,takeProfit={'trigger':str(trigger),'execution':'market'})['id']
        holder_plan=protect(long,original,125)
        short_plan=protect(passive,candidate,85)
        reduced_plan=protect(winner,candidate,125)
        self.stage(105)
        path='/positions/adl?symbol=SOLUSDT&contract='+candidate
        self.f.api(path,outsider,want=404);self.f.api(path,want=401)
        self.assertEqual(self.f.api(path,passive)['level'],0)
        rank=self.f.api(path,winner)
        self.assertEqual((rank['level'],rank['rank'],rank['total']),(5,1,2))
        own_open=self.orders(winner,'buy','.1',96)['id']
        eth_order=self.order(winner,'buy','.01',1910,venue='perp',sym='ETH',leverage=10)['id']
        live=self.order(winner,'sell','.75',115,venue='perp',sym='SOL',contract=candidate,intent='close')['id']
        rows=self.meet(short,114)
        self.wait_for(lambda:len(self.history(short))==2)
        selected=self.history(winner)[0]
        self.assertEqual((selected['origin'],selected['adlRole'],selected['side'],selected['exit'],selected['quantity'],selected['realized'],selected['profitDifference']),
                         (candidate,'reduced','long','110','0.75','7.5','3'))
        self.assertEqual(self.history(passive)[0]['adlRole'],'carried')
        owner_rows=self.history(long)
        carried=next(r for r in owner_rows if r['adlRole']=='carried')
        self.assertEqual(carried['carriedContract'],self.history(passive)[0]['carriedContract'])
        # The long holder is subsequently selected for ADL on the original residual.
        # Its earlier passive carry must participate in that owner's symbol-wide sweep.
        for who,plan,state in ((long,holder_plan,'cancelled'),(passive,short_plan,'armed')):
            family=self.f.api('/positions/exits?strategy=all&family='+plan,who)['items']
            inherited=[r for r in family if r['coverage']['parent']]
            self.assertEqual([(r['contract'],r['coverage']['cap'],r['state']) for r in inherited],
                             [(carried['carriedContract'],'0.75',state)])
            if who==long:self.assertIn('自动减仓',inherited[0]['reason'])
        limited=self.f.api('/positions/exits?strategy=all&family='+reduced_plan,winner)['items']
        self.assertEqual(len(limited),1)
        self.assertNotEqual(limited[0]['state'],'armed')
        proof=self.f.api('/staff/positions/exit-coverage/audit',self.admin)
        self.assertEqual((proof['transfers'],proof['mismatches']),(2,0),proof)
        self.assertEqual((selected['adlCancelledOrders'],selected['adlReleased']),(2,'0.96'))
        self.assertEqual(self.wallet(winner,'futures'),Decimal('3007.5')-Decimal('1.91'))
        self.assertEqual(self.wallet(passive,'futures',field='held'),30)
        self.assertEqual(self.wallet(long,'futures',field='held'),45)
        self.assertEqual(self.wallet(short,'futures'),2980)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT buyer,seller,quantity,entry,long_margin,short_margin FROM contracts WHERE state='open'").fetchall(),
                             [(buyer,pass_id,75_000_000,110*10**8,45*10**8,30*10**8)])
            self.assertEqual(db.execute('SELECT state FROM orders WHERE id=?',(live,)).fetchone()[0],'cancelled')
            self.assertEqual(db.execute('SELECT state FROM orders WHERE id=?',(own_open,)).fetchone()[0],'cancelled')
            self.assertEqual(db.execute('SELECT state FROM orders WHERE id=?',(eth_order,)).fetchone()[0],'open')
            self.assertEqual(db.execute('SELECT COUNT(*) FROM fills').fetchone()[0],2)
        rid=selected['id']
        self.assertEqual(self.history(outsider,'?id='+rid),[])
        self.assertEqual(self.f.api('/tickets/records?type=liquidation&reference='+rid,winner)['items'][0]['key']['id'],rid)
        case=self.f.cmd(winner,'ticket',receipt={'type':'liquidation','id':rid},body='核对自动减仓')
        self.assertTrue(case['id'])
        for uid in (buyer,seller,pass_id,win_id):
            self.assertNotIn(uid,json.dumps(selected))
        self.f.stop();self.f.start()
        self.assertEqual(self.history(winner)[0],selected)
        report=self.inspect()
        self.assertEqual((report['adlExecutions'],report['adlAbsorbed'],report['uncovered']),(2,'8','0'))
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE perp_adl_executions SET rank_margin=rank_margin+100000 WHERE carried IS NOT NULL')
        report=self.f.api('/insurance/audit',self.admin)
        self.assertGreater(report['mismatches'],0)

    def test_reverse_side_reduction_and_fund_limited_partial_book_never_overdraw(self):
        losing,_=self.funded('distressed-long');original,_=self.funded('passive-short')
        peer,_=self.funded('priority-short');passive,_=self.funded('other-long');maker,_=self.funded('bid')
        self.orders(losing,'buy','2',100,10);self.orders(original,'sell','2',100,2)
        self.orders(passive,'buy','1',100,2);self.orders(peer,'sell','1',100,10)
        self.credit(self.admin,1);self.capital('1')
        self.stage(95);bid=self.orders(maker,'buy','1',88)['id']
        self.meet(losing,86)
        self.wait_for(lambda:len(self.history(losing))==3)
        self.assertEqual([(r['route'],r['quantity'],r['exit']) for r in reversed(self.history(losing))],
                         [('book','0.5','88'),('adl','1','90'),('adl','0.5','90')])
        self.assertEqual((self.history(peer)[0]['side'],self.history(peer)[0]['realized']),('short','10'))
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT state,remaining FROM orders WHERE id=?',(bid,)).fetchone(),('open',50_000_000))
        report=self.inspect()
        self.assertEqual((report['covered'],report['adlAbsorbed'],report['uncovered']),('1','6','0'))

    def test_reduced_trader_order_sweep_and_other_position_plan_resume_after_restart(self):
        long,_,short,_,maker=self.actors()
        self.orders(long,'buy','1',100,2);self.orders(maker,'sell','1',100,2)
        other=self.f.api('/positions/risk?symbol=SOLUSDT',maker)['selected']['id']
        plan=self.f.cmd(long,'position_exit',symbol='SOL',contract=other,
                takeProfit={'trigger':'120','execution':'limit','price':'120'},stopLoss=None,
                workingType='mark',sizeMode='fixed',quantity='0.1')['id']
        self.stage(105)
        deposits=[self.orders(long,'buy','.1',96)['id'] for _ in range(40)]
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("""CREATE TRIGGER fixture_sweep_fault BEFORE INSERT ON perp_adl_order_returns
                WHEN (SELECT COUNT(*) FROM perp_adl_order_returns)>=24 BEGIN SELECT RAISE(ABORT,'delayed refund'); END""")
        self.f.prices['SOL']=114
        self.wait_for(lambda:self.history(long) and self.history(long)[0].get('adlOrdersPending'))
        held=self.history(long)[0]
        self.assertEqual((held['adlRole'],held['adlCancelledOrders'],held['adlReleased']),('reduced',24,'23.04'))
        self.inspect()
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('DROP TRIGGER fixture_sweep_fault')
        self.f.start()
        self.wait_for(lambda:not self.history(long)[0]['adlOrdersPending'])
        done=self.history(long)[0]
        self.assertEqual((done['id'],done['adlCancelledOrders'],done['adlReleased'],done['adlCancelledPlans']),
                         (held['id'],40,'38.4',1))
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual({r[0] for r in db.execute('SELECT order_id FROM perp_adl_order_returns')},set(deposits))
            self.assertEqual(db.execute('SELECT state,reason FROM exit_plans WHERE id=?',(plan,)).fetchone(),('cancelled','自动减仓撤回同合约条件单'))
            self.assertEqual(db.execute('SELECT COUNT(*) FROM perp_adl_executions').fetchone()[0],1)
        self.assertNotIn('adlCancelledOrders',self.history(short)[0])
        self.inspect()

    def test_upgrading_an_existing_support_case_keeps_its_snapshot_and_open_uniqueness(self):
        who,_,_=self.user('previous-case')
        self.credit(who,30)
        tid=self.move(who,'spot',10)['id']
        key={'type':'transfer','id':tid}
        case=self.f.cmd(who,'ticket',receipt=key,body='原有划转咨询')['id']
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            original=db.execute('SELECT * FROM support_cases WHERE ticket=?',(case,)).fetchone()
            schema=db.execute("SELECT sql FROM sqlite_schema WHERE name='support_cases'").fetchone()[0].replace(",'liquidation'",'')
            db.executescript('DROP TRIGGER support_case_state;DROP INDEX support_case_open;ALTER TABLE support_cases RENAME TO fixture_cases;')
            db.execute(schema)
            db.executescript('INSERT INTO support_cases SELECT * FROM fixture_cases;DROP TABLE fixture_cases;')
        self.f.start()
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT * FROM support_cases WHERE ticket=?',(case,)).fetchone(),original)
            self.assertIn("'liquidation'",db.execute("SELECT sql FROM sqlite_schema WHERE name='support_cases'").fetchone()[0])
        self.assertEqual(self.f.cmd(who,'ticket',receipt=key,body='继续原咨询')['id'],case)
        self.f.cli('audit-support');self.inspect()
