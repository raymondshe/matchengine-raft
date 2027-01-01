"""Order matching and funds across normal HTTP entry points on a fresh local exchange."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import socket
import sqlite3
import subprocess
import uuid
from urllib.parse import urlencode
from urllib.error import URLError

from fixture import BIN, remove_account_stream_schema, remove_scaled_schema
from test_c2c_express import ExpressCase
from test_spot_conditions import leg


class SelfTrade(ExpressCase):
    def setUp(self):
        super().setUp()
        self.owner, self.uid, self.credentials = self.user('self-trade-owner')
        self.peer, self.peer_id, _ = self.user('self-trade-peer')
        for token in (self.owner, self.peer):
            self.credit(token, 5000)
            self.move(token, 'spot', 3500)
            self.move(token, 'futures', 1000)
            self.credit(token, 2, native=True)
            self.move(token, 'spot', 2, 'ETH')

    def events(self, token=None, oid=None, want=200, **params):
        if oid:
            params['order'] = oid
        return self.f.api(
            '/orders/prevented-matches?' + urlencode(params),
            token if token is not None else self.owner,
            want=want,
        )

    def record(self, oid, token=None):
        return self.f.api('/orders/receipt?order=' + oid, token or self.owner)

    def sql(self, query, *args):
        with closing(sqlite3.connect(self.f.db, timeout=6)) as db, db:
            return db.execute(query, args).fetchall()

    def audit(self, event):
        report = self.f.api('/orders/prevented-matches/' + event['id'] + '/audit', self.admin)
        self.assertEqual(report['mismatches'], 0, report)
        self.f.cli('audit-self-trades')

    def test_default_maker_price_time_order_then_real_fill_and_own_chart(self):
        first = self.order(self.peer, 'sell', '.02', 1990)['id']
        own = self.order(self.owner, 'sell', '.06', 1995)['id']
        last = self.order(self.peer, 'sell', '.04', 2000)['id']
        r = self.order(self.owner, 'buy', '.08', 2005)
        self.assertEqual(
            (r['state'], r['filled'], r['remaining'], r['preventedMatchCount']), ('open', '0.06', '0.02', 1)
        )
        matched = self.record(r['id'])
        self.assertTrue(matched['detail']['hasPrevention'])
        self.assertEqual([p['price'] for p in matched['items']], ['2000', '1990'])
        m = self.record(own)['detail']
        self.assertEqual(
            (m['state'], m['preventedQuantity'], m['filled'], m['remaining']),
            ('expired_in_match', '0.06', '0', '0'),
        )
        (event,) = self.events(oid=r['id'])['items']
        self.assertEqual(event['mode'], 'EXPIRE_MAKER')
        self.assertEqual(
            (event['maker']['id'], event['maker']['released'], event['taker']['released']),
            (own, '0.06', '0'),
        )
        self.assertEqual(self.events(oid=own)['items'], [event])
        self.audit(event)
        self.assertEqual(self.sql('SELECT sell FROM fills ORDER BY seq'), [(first,), (last,)])
        self.assertEqual(self.sql('SELECT count(*) FROM account_ticks WHERE uid=?', self.uid), [(2,)])
        self.assertEqual(self.wallet(self.owner, 'spot', 'USDT', 'held'), Decimal('40.1'))
        bars = self.f.api('/klines?source=venue-spot&symbol=ETHUSDT&interval=1d&details=true&activity=true')
        self.assertEqual(sum(Decimal(str(r[5])) for r in bars['rows']), Decimal('.06'))

    def test_taker_and_both_modes_expire_only_the_indicated_remainder(self):
        self.order(self.peer, 'sell', '.02', 1990)
        maker = self.order(self.owner, 'sell', '.08', 2000)['id']
        r = self.order(self.owner, 'buy', '.05', 2020, selfTradePreventionMode='EXPIRE_TAKER')
        self.assertEqual(
            (r['state'], r['filled'], r['preventedQuantity']), ('expired_in_match', '0.02', '0.03')
        )
        self.assertEqual(self.record(maker)['detail']['remaining'], '0.08')
        first = self.events()['items'][0]
        self.assertEqual(first['taker']['released'], '60.6')
        self.audit(first)
        both = self.order(
            self.owner, 'buy', '.03', 2020, kind='market', selfTradePreventionMode='EXPIRE_BOTH'
        )
        self.assertEqual((both['state'], both['filled']), ('expired_in_match', '0'))
        (event,) = self.events(oid=both['id'])['items']
        self.assertEqual(event['maker']['prevented'], '0.08')
        self.assertEqual(self.wallet(self.owner, 'spot', 'ETH', 'held'), 0)
        self.audit(event)
        self.assertEqual(self.sql('SELECT count(*) FROM fills'), [(1,)])

    def test_market_only_own_makers_commits_expiry_and_idempotency_survives_restart(self):
        asks = [self.order(self.owner, 'sell', '.05', 1900 + i)['id'] for i in range(3)]
        key = uuid.uuid4().hex
        body = dict(symbol='ETH', venue='spot', side='buy', type='market', price='2000', quantity='.1')
        ack = self.f.cmd(self.owner, 'order', nonce=key, **body)
        self.assertEqual(
            (ack['state'], ack['filled'], ack['remaining'], ack['preventedMatchCount']),
            ('expired', '0', '0.1', 3),
        )
        self.f.stop()
        self.f.start()
        self.assertEqual(self.f.cmd(self.owner, 'order', nonce=key, **body), ack)
        page = self.events(oid=ack['id'], limit=1)
        all_items = []
        while True:
            all_items += page['items']
            if not page['next']:
                break
            page = self.events(oid=ack['id'], limit=1, before=page['next'])
        self.assertEqual([e['maker']['id'] for e in all_items], list(reversed(asks)))
        self.assertEqual(self.wallet(self.owner, 'spot', 'USDT', 'held'), 0)
        self.assertEqual(self.wallet(self.owner, 'spot', 'ETH', 'held'), 0)
        self.assertEqual(self.sql('SELECT count(*) FROM fills'), [(0,)])
        self.f.cli('audit-self-trades')

    def test_decrement_partial_fill_followed_by_remaining_order_and_amendment(self):
        maker = self.order(self.owner, 'sell', '.12', 2000)['id']
        first = self.order(self.owner, 'buy', '.03', 2010, selfTradePreventionMode='DECREMENT')
        self.assertEqual(
            (first['filled'], first['preventedQuantity'], first['state']), ('0', '0.03', 'expired_in_match')
        )
        self.order(self.peer, 'buy', '.02', 2000)
        old = self.record(maker)['detail']
        self.assertEqual(
            (old['filled'], old['remaining'], old['preventedQuantity']), ('0.02', '0.07', '0.03')
        )
        amend = self.f.cmd(
            self.owner,
            'amend_order',
            id=maker,
            symbol='ETH',
            venue='spot',
            wallet='spot',
            price='2000',
            remaining='.06',
            expected={k: old[k] for k in ('revision', 'price', 'quantity', 'remaining')},
        )
        self.assertEqual(
            (amend['quantity'], amend['filledBefore'], amend['preventedBefore'], amend['filled']),
            ('0.11', '0.02', '0.03', '0'),
        )
        self.order(self.owner, 'sell', '.02', 2001)
        self.order(self.peer, 'sell', '.03', 2002)
        last = self.order(self.owner, 'buy', '.12', 2002, selfTradePreventionMode='DECREMENT')
        self.assertEqual(
            (last['state'], last['filled'], last['remaining'], last['preventedQuantity']),
            ('open', '0.03', '0.01', '0.08'),
        )
        q = self.f.api(
            '/orders/cancel-all/quote',
            self.owner,
            dict(wallet='spot', symbol='ETH', side='buy', category='orders'),
        )
        self.f.cmd(self.owner, 'cancel_all_orders', authorization=q['authorization'], nonce=q['id'])
        (item,) = self.f.api('/orders/cancel-all/' + q['id'], self.owner)['items']
        self.assertEqual((item['filled'], item['quantity']), ('0.03', '0.01'))
        self.f.cli('audit-cancel-orders')
        self.f.cli('audit-self-trades')

    def test_oco_backup_shrinks_and_real_trigger_submits_only_the_survivor(self):
        self.order(self.owner, 'sell', '.01', 2000)
        self.order(self.peer, 'buy', '.01', 2000)
        g = self.f.cmd(
            self.owner,
            'spot_condition',
            symbol='ETH',
            wallet='spot',
            side='buy',
            quantity='.1',
            takeProfit=leg('maker', 1950),
            stopLoss=leg('limit', 2080, 2100),
            selfTradePreventionMode='EXPIRE_TAKER',
        )
        self.order(self.owner, 'sell', '.04', 1950, selfTradePreventionMode='DECREMENT')
        (event,) = self.events()['items']
        self.assertEqual(event['oco'], {'id': g['id'], 'released': '5.2'})
        status = self.f.api('/spot/conditions?id=' + g['id'], self.owner)['items'][0]
        self.assertEqual(
            (status['state'], status['quantity'], status['preventedQuantity'], status['reserved']),
            ('armed', '0.1', '0.04', '124.8'),
        )
        self.order(self.owner, 'sell', '.01', 2100)
        self.order(self.peer, 'buy', '.01', 2100)
        status = self.f.api('/spot/conditions?id=' + g['id'], self.owner)['items'][0]
        self.assertEqual(
            (status['state'], status['order']['remaining'], status['order']['filled']),
            ('working', '0.06', '0'),
        )
        self.assertEqual(
            self.record(status['order']['id'])['detail']['selfTradePreventionMode'], 'EXPIRE_TAKER'
        )
        self.assertEqual(self.wallet(self.owner, 'spot', 'USDT', 'held'), Decimal('124.8'))
        self.audit(event)

    def test_isolated_borrow_from_two_wallets_honours_the_maker_repayment_choice(self):
        self.credit(self.admin, 1, native=True)
        self.f.cmd(self.admin, 'fund_pool', asset='ETH', quantity='1')
        self.move(self.owner, 'margin:ETH', 350)
        for auto in (True, False):
            maker = self.order(
                self.owner,
                'sell',
                '.04',
                2100,
                wallet='margin',
                maxBorrow='.04',
                sideEffectType='MARGIN_BUY',
                autoRepayAtCancel=auto,
            )['id']
            self.order(self.owner, 'buy', '.03', 2100, selfTradePreventionMode='EXPIRE_BOTH')
            (e,) = self.events(oid=maker)['items']
            m = e['maker']
            self.assertEqual(
                (m['wallet'], m['asset'], m['released'], m['repaid']),
                ('margin:ETH', 'ETH', '0.04', '0.04' if auto else '0'),
            )
            self.assertEqual(bool(m['loanReceipt']), auto)
            self.audit(e)
        self.assertEqual(self.wallet(self.owner, 'margin:ETH', 'ETH'), Decimal('.04'))

    def test_perpetual_reduce_only_condition_and_both_sides_leave_actual_positions_intact(self):
        flags = dict(venue='perp', leverage=5)
        self.order(self.peer, 'sell', '.1', 2000, **flags)
        self.order(self.owner, 'buy', '.1', 2000, **flags)
        cid = self.f.api('/positions/risk?symbol=ETHUSDT', self.owner)['selected']['id']
        self.order(self.owner, 'buy', '.06', 1950, **flags)
        r = self.order(
            self.owner,
            'sell',
            '.06',
            1950,
            intent='close',
            contract=cid,
            selfTradePreventionMode='EXPIRE_BOTH',
            **flags,
        )
        self.assertEqual((r['filled'], r['state']), ('0', 'expired_in_match'))
        (event,) = self.events(oid=r['id'])['items']
        self.assertEqual((event['maker']['released'], event['taker']['released']), ('23.4', '0'))
        self.assertEqual(
            self.sql('SELECT quantity,state FROM contracts WHERE id=?', cid), [(10000000, 'open')]
        )
        self.audit(event)
        self.order(self.owner, 'buy', '.01', 1950, selfTradePreventionMode='DECREMENT', want=422, **flags)
        plan = self.f.cmd(
            self.owner,
            'position_exit',
            symbol='ETH',
            contract=cid,
            sizeMode='all',
            workingType='mark',
            stopLoss={'trigger': '1950', 'execution': 'market'},
            selfTradePreventionMode='EXPIRE_TAKER',
        )
        self.order(self.owner, 'buy', '.04', 1950, **flags)
        self.f.prices['ETH'] = 1949
        self.wait_for(
            lambda: self.f.api('/positions/exits', self.owner)['items'][0]['state'] == 'triggered'
        )
        p = self.f.api('/positions/exits', self.owner)['items'][0]
        self.assertEqual(p['id'], plan['id'])
        self.assertEqual(
            (p['order']['state'], p['order']['filled'], p['order']['preventedQuantity']),
            ('expired_in_match', '0', '0.1'),
        )
        self.f.cli('audit-self-trades')

    def test_triggered_child_expires_the_parent_orders_resting_remainder_in_the_same_command(self):
        self.order(self.peer, 'sell', '.01', 2000)
        self.order(self.owner, 'buy', '.01', 2000)
        self.f.cmd(
            self.owner,
            'spot_condition',
            symbol='ETH',
            wallet='spot',
            side='sell',
            quantity='.05',
            takeProfit=leg('limit', 2048, 2050),
            selfTradePreventionMode='EXPIRE_MAKER',
        )
        self.order(self.peer, 'sell', '.01', 2050)
        parent = self.order(self.owner, 'buy', '.04', 2050)
        self.assertEqual(
            (parent['state'], parent['filled'], parent['preventedQuantity'], parent['preventedMatchCount']),
            ('expired_in_match', '0.01', '0.03', 1),
        )
        (event,) = self.events(oid=parent['id'])['items']
        self.assertEqual(event['maker']['id'], parent['id'])
        self.assertEqual((event['maker']['released'], event['taker']['after']), ('61.5', '0.05'))
        self.audit(event)

    def test_post_only_fok_unsupported_modes_and_cross_account_visibility(self):
        self.order(self.owner, 'sell', '.03', 2000)
        self.order(self.owner, 'buy', '.03', 2000, kind='limit_maker', want=422)
        self.order(self.peer, 'sell', '.02', 2001)
        fok = self.order(self.owner, 'buy', '.02', 2001, timeInForce='FOK')
        self.assertEqual(fok['filled'], '0.02')
        self.assertEqual(self.events()['items'], [])
        for mode in ('NONE', 'TRANSFER', {}, None):
            self.order(self.owner, 'buy', '.01', 2000, selfTradePreventionMode=mode, want=422)
        x = self.order(self.owner, 'buy', '.01', 2000, selfTradePreventionMode='EXPIRE_BOTH')
        (e,) = self.events()['items']
        self.events(self.peer, x['id'], 404)
        self.events('', want=401)
        self.events(self.support, scope='platform', want=403)
        self.events(self.peer, scope='platform', want=403)
        self.assertEqual(self.events(self.admin, scope='platform')['items'], [e])
        self.events(self.peer, before=e['seq'], want=422)
        self.f.api('/orders/prevented-matches/' + e['id'] + '/audit', self.owner, want=403)
        self.audit(e)

    def test_journal_failure_rolls_back_both_orders_and_audit_detects_discrepancies(self):
        maker = self.order(self.owner, 'sell', '.05', 2000)['id']
        self.sql(
            "CREATE TRIGGER fail_stp BEFORE INSERT ON prevented_matches BEGIN SELECT RAISE(ABORT,'stop event write'); END"
        )
        self.order(self.owner, 'buy', '.04', 2000, selfTradePreventionMode='EXPIRE_BOTH', want=500)
        self.sql('DROP TRIGGER fail_stp')
        self.assertEqual(self.record(maker)['detail']['remaining'], '0.05')
        self.assertEqual(self.wallet(self.owner, 'spot', 'USDT'), 3500)
        self.assertEqual(self.events()['items'], [])
        self.order(self.owner, 'buy', '.04', 2000, selfTradePreventionMode='EXPIRE_BOTH')
        (e,) = self.events()['items']
        self.audit(e)
        self.sql('UPDATE prevented_matches SET taker_released=taker_released+1 WHERE id=?', e['id'])
        self.assertGreater(
            self.f.api('/orders/prevented-matches/' + e['id'] + '/audit', self.admin)['ledger'], 0
        )

    def test_expired_oco_releases_two_holds_and_working_partial_reports_only_real_fills(self):
        self.order(self.owner, 'sell', '.01', 2000)
        self.order(self.peer, 'buy', '.01', 2000)

        def group():
            return self.f.cmd(
                self.owner,
                'spot_condition',
                symbol='ETH',
                wallet='spot',
                side='buy',
                quantity='.1',
                takeProfit=leg('maker', 1950),
                stopLoss=leg('limit', 2080, 2100),
            )

        first = group()
        self.order(self.owner, 'sell', '.02', 1950, selfTradePreventionMode='EXPIRE_BOTH')
        (e,) = self.events()['items']
        self.assertEqual(e['oco'], {'id': first['id'], 'released': '13'})
        self.assertEqual(e['maker']['released'], '195')
        self.audit(e)
        self.assertEqual(
            self.f.api('/spot/conditions?id=' + first['id'], self.owner)['items'][0]['state'], 'expired'
        )
        second = group()
        self.order(self.peer, 'sell', '.04', 1950)
        self.order(self.owner, 'sell', '.03', 1950, selfTradePreventionMode='EXPIRE_BOTH')
        latest = self.events()['items'][0]
        self.assertIsNone(latest['oco'])
        p = self.f.api('/spot/conditions?id=' + second['id'], self.owner)['items'][0]
        self.assertEqual(
            (p['state'], p['order']['filled'], p['order']['preventedQuantity']), ('expired', '0.04', '0.06')
        )
        self.assertEqual(self.wallet(self.owner, 'spot', 'USDT', 'held'), 0)
        self.audit(latest)

    def test_spot_replacement_after_decrement_records_only_new_order_preventions(self):
        ask = self.order(self.owner, 'sell', '.1', 2100, selfTradePreventionMode='EXPIRE_TAKER')['id']
        self.order(self.owner, 'buy', '.02', 2100, selfTradePreventionMode='DECREMENT')
        self.order(self.peer, 'buy', '.02', 2100)
        bid = self.order(self.owner, 'buy', '.04', 2000)['id']
        old = self.record(ask)['detail']
        result = self.f.cmd(
            self.owner,
            'amend_order',
            id=ask,
            symbol='ETH',
            venue='spot',
            wallet='spot',
            price='2000',
            remaining='.07',
            expected={k: old[k] for k in ('revision', 'price', 'quantity', 'remaining')},
        )
        self.assertEqual(
            (
                result['method'],
                result['filledBefore'],
                result['preventedBefore'],
                result['filled'],
                result['preventedQuantity'],
                result['state'],
            ),
            ('replace', '0.02', '0.02', '0', '0.07', 'expired_in_match'),
        )
        self.assertNotEqual(result['id'], ask)
        self.assertEqual(self.record(bid)['detail']['remaining'], '0.04')
        (event,) = self.events(oid=result['id'])['items']
        self.assertEqual(self.events(id=event['id'])['items'], [event])
        self.events(self.peer, id=event['id'], want=404)
        self.assertEqual(self.events(self.admin, id=event['id'], scope='platform')['items'], [event])
        self.audit(event)

    def test_two_service_processes_do_not_count_a_prevention_as_a_fill(self):
        import copy
        from threading import Barrier

        maker = self.order(self.owner, 'sell', '.06', 2000)['id']
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        other = copy.copy(self.f)
        other.base = 'http://127.0.0.1:' + str(port)
        process = subprocess.Popen(
            [BIN, 'serve'],
            env={**self.f.env, 'EXCHANGE_BIND': '127.0.0.1:' + str(port)},
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:

            def ready():
                self.assertIsNone(process.poll())
                try:
                    return other.api('/health')['status'] == 'ok'
                except URLError:
                    return False

            self.wait_for(ready)
            gate = Barrier(2)

            def buy(pair):
                gate.wait(timeout=5)
                instance, token = pair
                return instance.cmd(
                    token,
                    'order',
                    side='buy',
                    quantity='.04',
                    price='2000',
                    symbol='ETH',
                    venue='spot',
                    type='limit',
                    selfTradePreventionMode='EXPIRE_BOTH',
                )

            with ThreadPoolExecutor(2) as pool:
                r, peer = pool.map(buy, [(other, self.owner), (self.f, self.peer)])
            self.assertEqual(r['filled'], '0')
            (event,) = self.events(oid=maker)['items']
            self.assertEqual(Decimal(event['maker']['prevented']) + Decimal(peer['filled']), Decimal('.06'))
            self.assertEqual(self.record(maker)['detail']['filled'], peer['filled'])
            self.audit(event)
        finally:
            process.terminate()
            process.wait(timeout=6)

    def test_spot_prefix_keeps_price_time_priority_and_falls_back_at_a_shared_reserve(self):
        self.order(self.peer, 'sell', '.01', 2000)
        self.order(self.owner, 'buy', '.01', 2000)
        front = [self.order(self.owner, 'buy', '.01', 1980)['id'] for _ in range(4)]
        group = self.f.cmd(
            self.owner,
            'spot_condition',
            symbol='ETH',
            wallet='spot',
            side='buy',
            quantity='.01',
            takeProfit=leg('maker', 1980),
            stopLoss=leg('limit', 2080, 2100),
        )
        child = self.f.api('/spot/conditions?id=' + group['id'], self.owner)['items'][0]['order']['id']
        own = self.order(self.owner, 'buy', '.01', 1980)['id']
        peer = self.order(self.peer, 'buy', '.03', 1980)['id']
        behind = self.order(self.owner, 'buy', '.01', 1980)['id']
        fill = self.order(self.owner, 'sell', '.02', 1980)
        self.assertEqual((fill['filled'], fill['remaining'], fill['preventedMatchCount']), ('0.02', '0', 6))
        events = list(reversed(self.events(oid=fill['id'])['items']))
        self.assertEqual([row['maker']['id'] for row in events], [*front, child, own])
        self.assertEqual(events[4]['oco'], {'id': group['id'], 'released': '1'})
        self.assertTrue(all(row['maker']['released'] == '19.8' for row in events))
        self.assertEqual(self.record(behind)['detail']['remaining'], '0.01')
        self.assertEqual(self.record(peer, self.peer)['detail']['remaining'], '0.01')
        self.assertEqual(self.sql('SELECT buy FROM fills WHERE sell=?', fill['id']), [(peer,)])
        for event in events:
            self.audit(event)
        # The per-event movements must preserve the same running balances as individual releases.
        moves = self.sql(
            "SELECT free_after,held_after FROM movements WHERE uid=? AND reason='自成交保护退回挂单冻结' ORDER BY seq",
            self.uid,
        )
        for previous, current in zip(moves[:3], moves[1:4]):
            self.assertEqual((current[0] - previous[0], previous[1] - current[1]), (1980000000, 1980000000))

    def test_error_midway_through_a_spot_block_rolls_back_the_entire_command(self):
        makers = [self.order(self.owner, 'sell', '.01', 2000)['id'] for _ in range(6)]
        self.sql(
            "CREATE TRIGGER interrupt_receipt BEFORE INSERT ON prevented_matches WHEN NEW.maker='"
            + makers[4]
            + "' BEGIN SELECT RAISE(ABORT,'temporary journal failure'); END"
        )
        key = uuid.uuid4().hex
        fields = dict(venue='spot', symbol='ETH', type='limit', side='buy', price='2000', quantity='.01')
        self.f.cmd(self.owner, 'order', nonce=key, want=500, **fields)
        self.assertEqual(
            self.sql("SELECT count(*) FROM orders WHERE uid=? AND state='open'", self.uid), [(6,)]
        )
        self.assertEqual(self.wallet(self.owner, 'spot', 'ETH', 'held'), Decimal('.06'))
        self.assertEqual(self.events()['items'], [])
        self.sql('DROP TRIGGER interrupt_receipt')
        retry = self.f.cmd(self.owner, 'order', nonce=key, **fields)
        self.assertEqual((retry['filled'], retry['preventedMatchCount']), ('0', 6))
        self.assertEqual(self.wallet(self.owner, 'spot', 'ETH', 'held'), 0)
        self.f.cli('audit-self-trades')

    def test_upgrade_keeps_original_orders_balances_and_historical_unknown_policy(self):
        old = self.order(self.owner, 'sell', '.05', 2000)['id']
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db, db:
            remove_account_stream_schema(db)
            remove_scaled_schema(db)
            # Grid renewal also depends on the STP quantity.
            db.executescript("DROP TRIGGER IF EXISTS grid_finish; DROP TRIGGER IF EXISTS grid_leg_proof; DROP VIEW IF EXISTS spot_grid_heads;")
            db.executescript(
                'DROP VIEW stp_spot_maker_expirations; DROP TRIGGER account_stp_changed; DROP TABLE prevented_matches;'
            )
            for table, cols in [
                ('orders', ['stp_mode', 'stp_prevented']),
                ('spot_plans', ['stp_mode', 'stp_prevented']),
                ('exit_plans', ['stp_mode']),
                ('order_amendments', ['stp_before', 'stp_during']),
            ]:
                for column in cols:
                    db.execute('ALTER TABLE ' + table + ' DROP COLUMN ' + column)
            projection = ','.join(r[1] for r in db.execute('pragma table_info(orders)'))
            original = db.execute('SELECT ' + projection + ' FROM orders').fetchall()
            balances = db.execute('SELECT * FROM wallets ORDER BY uid,wallet,asset').fetchall()
        self.f.start()
        self.assertEqual(self.sql('SELECT ' + projection + ' FROM orders'), original)
        self.assertEqual(self.sql('SELECT * FROM wallets ORDER BY uid,wallet,asset'), balances)
        self.assertEqual(self.events()['items'], [])
        self.assertIsNone(self.record(old)['detail']['selfTradePreventionMode'])
        self.order(self.owner, 'buy', '.03', 2000)
        (e,) = self.events(oid=old)['items']
        self.audit(e)
