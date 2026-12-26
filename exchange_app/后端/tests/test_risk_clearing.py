"""Durable mark settlement, isolated market admission and ordered condition replay."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
import sqlite3
import time
import uuid

from fixture import Instance
from test_platform import PlatformCase


class RiskClearing(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.admin = self.f.api('/login', data=self.f.staff['平台管理员'])['token']

    def account(self, name):
        token, uid, _ = self.user(name)
        self.credit(token, 3000)
        self.move(token, 'futures', 3000)
        return token, uid

    def sql(self, query, args=()):
        with closing(sqlite3.connect(self.f.db)) as db, db:
            return db.execute(query, args).fetchall()

    def sol(self, actor, side, size, price, **kwargs):
        return self.order(actor, side, size, price, sym='SOL', venue='perp', leverage=10, **kwargs)

    def market(self):
        return self.f.api('/market?venue=perp&symbol=SOL')

    def mark(self, price):
        self.f.prices['SOL'] = price
        self.wait_for(lambda: self.market()['mark']['price'] == str(price))

    def fault_after_first_slice(self, event, predicate='1'):
        # Force a recoverable write failure only after the first slice has actually committed.
        self.sql(f"""CREATE TRIGGER fixture_unposted_slice BEFORE INSERT ON {event}
            WHEN ({predicate}) AND EXISTS(SELECT 1 FROM perp_risk_runs WHERE symbol='SOL' AND stage<>'done' AND slices>=1)
            BEGIN SELECT RAISE(ABORT,'fixture unavailable ledger'); END""")

    def assert_audit(self):
        report = self.f.api('/insurance/audit', self.admin)
        self.assertEqual(report['mismatches'], 0, report)
        self.f.cli('audit-insurance')

    def test_partial_book_is_resumed_fifo_before_a_newer_mark_or_same_market_order(self):
        buyer, buyer_id = self.account('long')
        short, _ = self.account('short')
        maker, _ = self.account('maker')
        self.credit(self.admin, 32)
        self.f.cmd(self.admin, 'fund_insurance', symbol='SOL', quantity='32')
        self.sol(buyer, 'buy', '6.4', 100)
        self.sol(short, 'sell', '6.4', 100)
        self.mark(105)
        maker_ids = [self.sol(maker, 'sell', '.1', 112)['id'] for _ in range(64)]
        resting, _ = self.account('resting-only-in-sol')
        self.order(resting,'buy','.01',2000,sym='ETH',venue='perp',leverage=5)
        self.order(short,'sell','.01',2000,sym='ETH',venue='perp',leverage=5)
        untouched = self.sol(resting,'sell','.1',114.5)['id']
        close_all = self.f.api('/positions/close-all/quote',resting)['authorization']
        self.assertTrue(close_all)

        self.fault_after_first_slice('perp_liquidations')
        self.mark(114)
        status = self.market()['riskSettlement']
        self.assertEqual(status['stage'], 'positions')
        first_count = self.sql("SELECT COUNT(*) FROM perp_liquidations")[0][0]
        self.assertTrue(0 < first_count < 64)
        self.assert_audit()
        safe_key = uuid.uuid4().hex
        with ThreadPoolExecutor(2) as pool:
            blocked = pool.submit(self.sol, maker, 'buy', '.1', 104, want=503, nonce=safe_key)
            # Close-all also cancels resting opening orders in markets where this account has no position.
            group = pool.submit(self.f.cmd,resting,'position_close_all',authorization=close_all,want=503)
            self.order(short, 'sell', '.01', 2000, sym='ETH', venue='perp', leverage=5)
            self.assertEqual(self.order(buyer,'buy','.01',2000,sym='ETH',venue='perp',leverage=5)['state'], 'filled')
            blocked.result(timeout=10)
            group.result(timeout=10)
        self.assertEqual(self.sql("SELECT state FROM orders WHERE id=?", (untouched,)), [('open',)])
        self.assertFalse(self.sql("SELECT 1 FROM commands WHERE nonce=?", (safe_key,)))
        self.f.prices['SOL'] = 105
        self.wait_for(lambda: self.market()['riskSettlement']['waitingSamples'] > 0)
        self.assertEqual(self.market()['mark']['price'], '114')
        self.assertEqual(self.sql("SELECT COUNT(*) FROM perp_liquidations")[0][0], first_count)

        self.f.stop()
        self.sql("DROP TRIGGER fixture_unposted_slice")
        self.f.start()
        self.wait_for(lambda: self.market()['mark']['price'] == '105' and
                      self.market()['riskSettlement']['stage'] == 'done')
        result = self.f.api('/market/risk-settlement?symbol=SOL&id=' + status['id'])
        self.assertGreater(result['slices'], 1)
        self.assertEqual((result['bookFills'], result['waitingSamples']), (64, 0))
        self.f.api('/market/risk-settlement?symbol=BTC&id=' + status['id'], want=404)
        self.assertNotIn(buyer_id, json.dumps(result))
        sells = self.sql("SELECT f.sell FROM perp_risk_receipts x JOIN perp_liquidations l ON l.contract=x.contract "
                         "JOIN fills f ON f.seq=l.fill_seq WHERE x.run=? ORDER BY f.seq", (status['id'],))
        self.assertEqual([row[0] for row in sells], maker_ids)
        self.assertEqual(self.f.api('/insurance/fund?symbol=SOL')['balance'], '19.2')
        self.assertEqual(self.f.api('/positions/liquidations?limit=1',buyer)['items'][0]['clearingId'], status['id'])
        placed = self.sol(maker,'buy','.1',104,nonce=safe_key)
        self.assertEqual(placed['id'], self.sol(maker,'buy','.1',104,nonce=safe_key)['id'])
        self.assert_audit()
        self.sql("UPDATE perp_risk_runs SET book_fills=book_fills+1 WHERE seq=?", (status['id'],))
        self.assertGreater(self.f.api('/insurance/audit',self.admin)['clearingErrors'], 0)

    def test_open_order_refunds_and_superseded_reductions_recover_once(self):
        self.credit(self.admin,20)
        self.f.cmd(self.admin,'fund_insurance',symbol='SOL',quantity='20')
        long, _ = self.account('long')
        short, uid = self.account('short')
        maker, _ = self.account('maker')
        self.sol(long, 'buy', '2', 100)
        self.sol(short, 'sell', '2', 100)
        self.mark(105)
        lot = self.f.api('/positions/risk?symbol=SOLUSDT', long)['selected']['id']
        short_close = self.sol(short,'buy','.2',99,intent='close',contract=lot)['id']
        long_close = self.sol(long,'sell','.2',115,intent='close',contract=lot)['id']
        ids = [self.sol(short, 'sell', '.1', 111)['id'] for _ in range(72)]
        maker_id = self.sol(maker, 'sell', '1', 112)['id']
        self.fault_after_first_slice('perp_liq_cancellations')
        self.mark(114)
        run = self.market()['riskSettlement']['id']
        first = self.sql("SELECT COUNT(*) FROM perp_liq_cancellations")[0][0]
        self.assertTrue(0 < first < len(ids))
        self.assertEqual(self.sql("SELECT COUNT(*) FROM perp_liquidations")[0][0], 0)
        self.assertEqual(self.sql("SELECT state FROM orders WHERE id=?", (maker_id,)), [('open',)])
        self.assert_audit()
        self.f.stop()
        self.sql("DROP TRIGGER fixture_unposted_slice")
        self.f.start()
        self.wait_for(lambda: self.market()['riskSettlement']['stage'] == 'done')
        got = self.sql("SELECT order_id,released FROM perp_liq_cancellations WHERE uid=?", (uid,))
        self.assertEqual({row[0] for row in got}, set(ids))
        self.assertEqual(sum(row[1] for row in got), 72 * 111_000_000)
        self.assertEqual(self.sql("SELECT COUNT(*) FROM movements WHERE reason='强平前撤回开仓余量' AND uid=?", (uid,)), [(72,)])
        self.assertEqual(self.f.api('/market/risk-settlement?symbol=SOL&id='+run)['bookFills'], 1)
        self.assertEqual(self.sql("SELECT COUNT(*) FROM perp_liquidations WHERE route='paired'"), [(1,)])
        self.assertEqual(self.sql("SELECT state,remaining FROM orders WHERE id IN (?,?) ORDER BY seq",
                                  (short_close,long_close)), [('cancelled',20_000_000),('cancelled',20_000_000)])
        self.assertFalse(self.sql("SELECT 1 FROM fills WHERE buy IN (?,?) OR sell IN (?,?)",
                                  (short_close,long_close,short_close,long_close)))
        self.assert_audit()

    def test_mark_condition_burst_and_trade_event_keep_their_original_price(self):
        a, _ = self.account('long')
        b, _ = self.account('short')
        maker, _ = self.account('maker')
        self.order(a,'buy','4',100,sym='SOL',venue='perp',leverage=2)
        for _ in range(40):
            self.order(b,'sell','.1',100,sym='SOL',venue='perp',leverage=2)
        lots = self.sql("SELECT id FROM contracts ORDER BY rowid")
        self.sol(maker,'buy','4',99)
        plans = [self.f.cmd(a,'position_exit',symbol='SOL',contract=lot,
                           workingType='mark',sizeMode='all',
                           takeProfit={'trigger':'104','execution':'market'},stopLoss=None)['id'] for (lot,) in lots]
        self.mark(105)
        self.wait_for(lambda: self.sql("SELECT COUNT(*) FROM exit_plans WHERE state='triggered'") == [(40,)])
        self.wait_for(lambda: self.market()['riskSettlement']['stage']=='done')
        status = self.market()['riskSettlement']
        fired = self.sql("SELECT id,observed_ms,observed_price FROM exit_plans ORDER BY seq")
        self.assertEqual([row[0] for row in fired],plans)
        self.assertEqual({(at, price) for _,at,price in fired}, {(status['sampleMs'],105*10**8)})
        self.assertGreater(status['slices'], 1)
        self.assertEqual(status['bookFills'], 0)
        self.assert_audit()

    def test_funding_cutoff_protects_free_usdt_across_markets_during_a_clearing(self):
        self.credit(self.admin,20)
        self.f.cmd(self.admin,'fund_insurance',symbol='SOL',quantity='20')
        from test_perp_funding import SLOTS, clock, prepare_window
        a, uid = self.account('long')
        b, _ = self.account('short')
        maker, maker_id = self.account('liquidity')
        self.order(a,'buy','.01',60000,sym='BTC',venue='perp',leverage=10)
        self.order(b,'sell','.01',60000,sym='BTC',venue='perp',leverage=10)
        self.sol(a,'buy','4.8',100)
        self.sol(b,'sell','4.8',100)
        self.mark(105)
        for _ in range(48):
            self.sol(maker,'sell','.1',112)
        self.fault_after_first_slice('perp_liquidations')
        self.mark(114)
        cutoff = clock() + 300
        with closing(sqlite3.connect(self.f.db)) as db, db:
            prepare_window(db,'BTC',cutoff,[0]*SLOTS,60000)
        self.wait_for(lambda: clock() >= cutoff)
        self.f.prices['BTC'] = 60100
        # This free wallet participates in the BTC fee even though SOL is settling.
        self.f.cmd(a, 'transfer', **{'from':'futures','to':'funding','asset':'USDT','quantity':'1'}, want=503)
        self.wait_for(lambda: self.sql("SELECT 1 FROM perp_risk_waiting_marks WHERE symbol='BTC' LIMIT 1"))
        self.assertFalse(self.sql("SELECT 1 FROM perp_funding_periods WHERE symbol='BTC' AND ends_ms=?", (cutoff,)))
        self.f.cmd(self.admin,'user_control',target=maker_id,field='frozen',value=True,reason='核对未结资金')
        self.assertTrue(self.me(maker)['user']['frozen'])

        self.sql('DROP TRIGGER fixture_unposted_slice')
        self.wait_for(lambda:self.f.api('/market?venue=perp&symbol=BTC')['mark']['price']=='60100')
        rows = self.sql("SELECT p.state,f.payer,f.from_free,f.from_margin FROM perp_funding_payments f "
                        "JOIN perp_funding_periods p ON p.seq=f.period WHERE p.symbol='BTC' AND p.ends_ms=?", (cutoff,))
        self.assertEqual(rows,[('settled',uid,6_000_000,0)])
        self.f.cmd(a, 'transfer', **{'from':'futures','to':'funding','asset':'USDT','quantity':'1'})
        self.assert_audit()

    def test_restart_after_mark_expires_pairs_the_remainder_without_stale_book_trades(self):
        self.credit(self.admin,20)
        self.f.cmd(self.admin,'fund_insurance',symbol='SOL',quantity='20')
        long, _ = self.account('long')
        short, _ = self.account('short')
        maker, _ = self.account('maker')
        self.sol(long,'buy','4.8',100)
        self.sol(short,'sell','4.8',100)
        self.mark(105)
        for _ in range(48):
            self.sol(maker,'sell','.1',112)
        self.fault_after_first_slice('perp_liquidations')
        self.mark(114)
        run = self.market()['riskSettlement']
        already_matched = run['bookFills']
        self.assertTrue(0 < already_matched < 48)
        self.f.mark_times['SOL'] = run['sampleMs']
        self.f.stop()
        self.sql('DROP TRIGGER fixture_unposted_slice')
        # No signer, tester or client supplies a newer quote while the service is down.
        time.sleep(max(0,(run['sampleMs']+90_200)/1000-time.time()))
        self.f.start()
        self.wait_for(lambda: self.market()['riskSettlement']['stage']=='done')
        status = self.f.api('/market/risk-settlement?symbol=SOL&id='+run['id'])
        self.assertEqual(status['bookFills'], already_matched)
        self.assertEqual(self.sql("SELECT COUNT(*) FROM perp_liquidations WHERE route='paired'"), [(1,)])
        self.assertEqual(self.sql("SELECT c.quantity,l.mark FROM perp_liquidations l JOIN contracts c ON c.id=l.contract WHERE l.route='paired'"),
                         [((48-already_matched)*10_000_000,114*10**8)])
        self.assert_audit()


    def test_queued_order_reauthenticates_the_installation_after_market_wakes(self):
        from test_email_security import new_device
        long, _ = self.account('long')
        short, _ = self.account('short')
        queued, uid, credentials = self.user('switched')
        self.credit(queued, 300)
        self.move(queued, 'futures', 300)
        self.sol(long,'buy','2',100)
        self.sol(short,'sell','2',100)
        self.mark(105)
        for _ in range(48):
            self.sol(short,'sell','.1',111)
        self.fault_after_first_slice('perp_liq_cancellations')
        self.mark(114)
        body={'kind':'order','venue':'perp','side':'buy','quantity':'.1','symbol':'SOL','price':'104','leverage':10,'type':'limit'}
        nonce=uuid.uuid4().hex
        other=new_device()
        self.assertEqual(self.f.api('/login',data=credentials,device=other),{'step':'verify_device'})
        proof=self.f.email_proof('device',credentials,other)
        with ThreadPoolExecutor(1) as pool:
            pending=pool.submit(self.f.api,'/command',queued,body,nonce,401)
            time.sleep(.15)
            self.assertFalse(pending.done())
            new=self.f.api('/login',data={**credentials,**proof,'deviceLabel':'第二台测试设备'},device=other)['token']
            self.sql("DROP TRIGGER fixture_unposted_slice")
            pending.result(timeout=7)
        self.assertFalse(self.sql("SELECT 1 FROM commands WHERE uid=? AND nonce=?",(uid,nonce)))
        receipt=self.f.api('/command',new,body,nonce,device=other)
        self.assertEqual(self.f.api('/command',new,body,nonce,device=other),receipt)
        self.assertEqual(self.sql("SELECT COUNT(*) FROM orders WHERE uid=?",(uid,)),[(1,)])
        self.assert_audit()
