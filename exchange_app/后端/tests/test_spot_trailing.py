"""Follow actual spot prints, book matching, OCO priority and collateral through the public API."""

from contextlib import closing
from decimal import Decimal
import sqlite3
import uuid

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_spot_pegs import terms, ticket


def trail(delta=100, price='1890', gate=None, **extra):
    rule = dict(execution='limit', timeInForce='GTC', trailingDelta=delta)
    if gate is not None:
        rule['trigger'] = str(gate)
    if price is not None:
        rule['price'] = str(price)
    return rule | extra


class SpotTrailing(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.uid, _ = self.user('trail-owner')
        self.m, _, _ = self.user('trail-book')
        self.d, _, _ = self.user('trail-print')
        for who in (self.a, self.m, self.d):
            self.credit(who, 3000)
            self.move(who, 'spot', 2500)
            self.credit(who, 1, native=True)
            self.move(who, 'spot', 1, 'ETH')
        self.print_at(2000)

    def print_at(self, price, qty='.003'):
        self.order(self.m, 'sell', qty, price)
        placed = self.order(self.d, 'buy', qty, price)
        return self.f.api('/orders/receipt?order=' + placed['id'], self.d)['items'][0]['seq']

    def place(self, side='sell', qty='.04', want=200, **legs):
        return self.f.cmd(
            self.a,
            'spot_trailing_condition',
            want=want,
            **(dict(wallet='spot', symbol='ETH', side=side, quantity=qty) | legs),
        )

    def row(self, p):
        return self.f.api('/spot/conditions?id=' + p['id'], self.a)['items'][0]

    def audit(self, legs, tracking, hits, bands, lists=0):
        expected = dict(
            available=True,
            legs=legs,
            tracking=tracking,
            crossings=hits,
            bands=bands,
            listActivations=lists,
            mismatches=0,
        )
        self.assertEqual(self.f.api('/spot/conditions/trailing/audit', self.admin), expected)
        self.assertEqual(command(self.f, 'audit-spot-trailing'), expected)
        for audit in (
            'audit-wallets',
            'audit-order-limits',
            'audit-spot-lists',
            'audit-condition-pegs',
            'audit-spot-pegs',
            'audit-spot-settlements',
            'audit-margin-conditions',
        ):
            self.assertEqual(command(self.f, audit)['mismatches'], 0, audit)

    def test_sell_starts_at_next_fill_tracks_high_and_fills_ioc_with_change_returned(self):
        p = self.place(stopLoss=trail(timeInForce='IOC'))
        self.assertEqual(
            (p['trailingLegs'], p['reserved']),
            ({'stopLoss': {'trailingDelta': 100, 'activationPrice': None}}, '0.04'),
        )
        self.assertEqual(self.row(p)['trailing']['stopLoss']['status'], 'waiting')
        first = self.print_at(1980)
        high = self.print_at(2010)
        self.print_at(2010)
        self.print_at('1989.91')
        t = self.row(p)['trailing']['stopLoss']
        self.assertEqual(
            (t['start']['seq'], t['extreme']['seq'], t['stopPrice'], t['status']),
            (first, high, '1989.9', 'tracking'),
        )
        self.audit(1, 1, 0, 1)
        self.order(self.m, 'buy', '.012', 1987)
        cross = self.print_at('1989.9')
        row = self.row(p)
        t = row['trailing']['stopLoss']
        self.assertEqual(
            (t['status'], t['crossing']['seq'], row['observedSeq'], row['state'], row['order']['filled']),
            ('triggered', cross, cross, 'expired', '0.012'),
        )
        self.assertEqual(
            (self.wallet(self.a, 'spot', 'ETH'), self.wallet(self.a, 'spot', 'ETH', field='held')),
            (Decimal('.988'), 0),
        )
        self.f.api('/spot/conditions/trailing/audit', self.a, want=403)
        self.audit(1, 0, 1, 0)

    def test_buy_stop_gate_then_low_rebound_pegs_to_the_actual_sale_book(self):
        p = self.place('buy', stopLoss=trail(price=None, gate=2100, **terms(offset=1)))
        self.print_at(1950)
        self.assertIsNone(self.row(p)['trailing']['stopLoss']['start'])
        gate = self.print_at(2110)
        low = self.print_at(2000)
        self.print_at('2019.99')
        self.order(self.m, 'sell', '.06', 2025)
        self.order(self.m, 'sell', '.02', 2030)
        cross = self.print_at(2020)
        r = self.row(p)
        t = r['trailing']['stopLoss']
        self.assertEqual(
            (t['start']['seq'], t['extreme']['seq'], t['stopPrice'], t['crossing']['seq']),
            (gate, low, '2020', cross),
        )
        self.assertEqual(
            (
                r['stopLoss']['trigger'],
                r['executionPricing']['fill'],
                r['executionPricing']['quote']['levels'],
                r['state'],
            ),
            ('2100', cross, ['2025', '2030'], 'filled'),
        )
        self.assertEqual(self.wallet(self.a, 'spot'), 2419)
        self.audit(1, 0, 1, 0)

    def test_shared_oco_collateral_maker_priority_and_protective_side_wins_simultaneous_crossings(self):
        both = self.place(takeProfit=trail(price='2080'), stopLoss=trail(price='1979'))
        self.assertEqual(self.wallet(self.a, 'spot', 'ETH', field='held'), Decimal('.04'))
        self.print_at(2000)
        self.audit(2, 2, 0, 1)
        self.order(self.m, 'buy', '.06', 1979)
        self.print_at(1980)
        row = self.row(both)
        self.assertEqual((row['winner'], row['state']), ('stopLoss', 'filled'))
        self.assertEqual(
            [row['trailing'][k]['status'] for k in ('takeProfit', 'stopLoss')], ['ended', 'triggered']
        )
        self.audit(2, 0, 2, 0)
        maker = self.place(takeProfit={'execution': 'maker', 'price': '2100'}, stopLoss=trail())
        self.print_at(2000)
        self.order(self.d, 'buy', '.01', 2100)
        r = self.row(maker)
        self.assertEqual(
            (r['winner'], r['state'], r['trailing']['stopLoss']['status']), ('takeProfit', 'working', 'ended')
        )
        self.f.cmd(self.a, 'cancel_spot_condition', id=maker['id'])
        self.audit(3, 0, 2, 0)

    def test_two_start_prices_merge_before_restart_and_reduce_without_resetting_extreme(self):
        one = self.place(stopLoss=trail())
        self.print_at(2005)
        two = self.place(stopLoss=trail())
        self.print_at(2000)
        self.audit(2, 2, 0, 2)
        high = self.print_at(2020)
        self.audit(2, 2, 0, 1)
        self.f.stop()
        self.f.start()
        snap = self.row(one)
        self.f.cmd(
            self.a, 'reduce_spot_condition', id=one['id'], remaining='.02', expected=snap['reductionTerms']
        )
        self.assertEqual(self.row(one)['trailing']['stopLoss']['extreme']['seq'], high)
        self.f.cmd(self.a, 'cancel_spot_condition', id=two['id'])
        self.print_at(1999)
        self.assertEqual(self.row(two)['trailing']['stopLoss']['status'], 'ended')
        self.assertEqual(self.row(one)['order']['remaining'], '0.02')
        self.f.cmd(self.a, 'cancel_spot_condition', id=one['id'])
        self.audit(2, 0, 1, 0)

    def test_follow_up_starts_only_on_the_print_after_the_working_order_fills_even_in_a_sweep(self):
        follow = dict(
            sizing='net', takeProfit=trail(price=None, **terms()), stopLoss=trail(delta=200, gate=1850)
        )
        body = ticket(qty='.01', price='1990', followUp=follow)
        nonce = uuid.uuid4().hex
        p = self.f.cmd(self.a, 'spot_trailing_list', nonce=nonce, **body)
        self.order(self.d, 'buy', '.02', 1985)
        self.order(self.m, 'sell', '.013', 1980)
        item = self.f.api('/spot/order-lists?id=' + p['id'], self.a)['items'][0]
        r = self.row({'id': item['plan']})
        self.assertEqual(
            (item['state'], item['effectiveTake']['trailingDelta'], r['referencePrice']),
            ('armed', 100, '1990'),
        )
        self.assertEqual(
            (r['trailing']['takeProfit']['start']['price'], r['trailing']['stopLoss']['status']),
            ('1985', 'waiting'),
        )
        self.assertEqual(r['takeProfit']['reservePrice'], '1990')
        with second_service(self.f) as peer:
            self.assertEqual(
                peer.api('/orders/requests/receipt', self.a, dict(kind='spot_trailing_list', **body), nonce)[
                    'item'
                ],
                p,
            )
        self.f.cmd(self.a, 'cancel_spot_condition', id=r['id'])
        self.audit(2, 0, 0, 0, 1)

    def test_invalid_rules_failed_replace_and_private_replay_leave_original_authorization_intact(self):
        for val in (0, 9, 2001, 10.5, '100', True):
            self.place(stopLoss=trail(val), want=422)
        self.place(stopLoss=trail(100, gate=2100), want=422)
        self.place(
            takeProfit={'execution': 'maker', 'price': '2100', 'trailingDelta': 100},
            stopLoss=trail(),
            want=422,
        )
        body = dict(
            wallet='spot', symbol='ETH', side='sell', quantity='.01', takeProfit=trail(delta=10, gate=2005)
        )
        self.f.cmd(self.a, 'spot_condition', want=422, **body)
        nonce = uuid.uuid4().hex
        p = self.f.cmd(self.a, 'spot_trailing_condition', nonce=nonce, **body)
        self.place(stopLoss=trail(2001), replace=p['id'], want=422)
        self.assertEqual(self.row(p)['state'], 'armed')
        self.assertEqual(
            self.f.api(
                '/spot/conditions/receipt', self.a, dict(kind='spot_trailing_condition', **body), nonce
            )['item'],
            p,
        )
        self.assertIsNone(
            self.f.api(
                '/spot/conditions/receipt', self.m, dict(kind='spot_trailing_condition', **body), nonce
            )['item']
        )
        self.print_at(2005)
        self.place(takeProfit=trail(delta=2000, gate=2025), replace=p['id'])
        ended = self.row(p)['trailing']['takeProfit']
        self.assertEqual(
            (ended['status'], ended['extreme']['price'], ended['stopPrice']), ('ended', '2005', '2002.995')
        )
        with closing(sqlite3.connect(self.f.db)) as db:
            for sql in (
                'DELETE FROM spot_trail_legs',
                'UPDATE spot_trail_legs SET delta=500',
                'UPDATE spot_trail_legs SET start_fill=NULL WHERE end_fill IS NOT NULL',
            ):
                with self.assertRaises(sqlite3.IntegrityError):
                    db.execute(sql)
        self.audit(2, 0, 0, 0)

    def test_isolated_price_gap_returns_released_credit_to_interest_and_principal(self):
        self.credit(self.admin, 120)
        self.f.cmd(self.admin, 'fund_pool', asset='USDT', quantity='120')
        self.move(self.a, 'margin:ETH', 150)
        plan = self.place(
            'buy',
            '.1',
            wallet='margin',
            stopLoss=trail(price=None, **terms()),
            maxBorrow='50',
            sideEffectType='AUTO_BORROW_REPAY',
            autoRepayAtCancel=True,
        )
        self.assertEqual((plan['reserved'], plan['marginCredit']['borrowed']), ('200', '50'))
        self.print_at(2000)
        self.order(self.m, 'sell', '.2', 2030)
        self.print_at(2020)
        row = self.row(plan)
        self.assertEqual(
            (
                row['state'],
                row['order'],
                row['trailing']['stopLoss']['status'],
                row['executionPricing']['quote']['peggedPrice'],
            ),
            ('expired', None, 'triggered', '2030'),
        )
        repayment, borrow = self.f.api('/margin/history?plan=' + plan['id'], self.a)['items']
        self.assertEqual((borrow['amount'], repayment['amount']), ('50', '50'))
        principal, interest = Decimal(repayment['principal']), Decimal(repayment['interest'])
        self.assertEqual(principal + interest, 50)
        self.assertEqual(Decimal(row['marginCredit']['openPrincipal']), 50 - principal)
        self.assertEqual(
            (self.wallet(self.a, 'margin:ETH'), self.wallet(self.a, 'margin:ETH', field='held')), (150, 0)
        )
        self.audit(1, 0, 1, 0)

    def test_another_market_order_nonfill_and_frozen_account_cannot_advance_the_tracker(self):
        p = self.place(stopLoss=trail(gate=1990))
        self.order(self.m, 'sell', '.003', 1950)
        refused = self.order(self.d, 'buy', '.1', 1950, timeInForce='FOK')
        self.assertEqual(refused['state'], 'expired')
        self.assertEqual(self.row(p)['trailing']['stopLoss']['status'], 'waiting')
        for token in (self.m, self.d):
            self.move(token, 'futures', 100)
        self.order(self.m, 'sell', '.1', 100, venue='perp', sym='SOL', leverage=5)
        self.order(self.d, 'buy', '.1', 100, venue='perp', sym='SOL', leverage=5)
        self.assertIsNone(self.row(p)['trailing']['stopLoss']['start'])
        self.f.cmd(
            self.admin, 'user_control', field='frozen', target=self.uid, value=True, reason='测试冻结跟踪委托'
        )
        self.order(self.d, 'buy', '.003', 1950)
        row = self.row(p)
        self.assertEqual(
            (row['state'], row['trailing']['stopLoss']['status'], row['trailing']['stopLoss']['start']),
            ('cancelled', 'ended', None),
        )
        self.assertEqual(self.wallet(self.a, 'spot', 'ETH', field='held'), 0)
        self.audit(1, 0, 0, 0)

    def test_audit_recomputes_the_extreme_from_individual_fills_and_checks_the_original_authorization(self):
        p = self.place(stopLoss=trail())
        first = self.print_at(2000)
        self.print_at(2010)
        self.audit(1, 1, 0, 1)
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute('UPDATE spot_trail_bands SET extreme_fill=?,extreme=200000000000', (first,))
            db.commit()
        self.assertGreater(self.f.api('/spot/conditions/trailing/audit', self.admin)['mismatches'], 0)
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute(
                "UPDATE commands SET result=json_remove(result,'$.trailingLegs') WHERE json_extract(result,'$.id')=?",
                (p['id'],),
            )
            db.commit()
        self.assertGreaterEqual(self.f.api('/spot/conditions/trailing/audit', self.admin)['mismatches'], 2)
