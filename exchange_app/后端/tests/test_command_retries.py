"""Authenticated retries join a pending trade or read a durable financial receipt."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
import sqlite3
import time
import uuid

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_email_security import new_device
from test_ledger_recovery import command
from test_trading_queue import buy


def key():
    return uuid.uuid4().hex


@contextmanager
def held_writer(f):
    with closing(sqlite3.connect(f.db)) as db:
        db.execute('BEGIN IMMEDIATE')
        try:
            yield db
        finally:
            db.rollback()


def until(read, predicate, timeout=5):
    deadline = time.monotonic() + timeout
    while True:
        result = read()
        if predicate(result):
            return result
        if time.monotonic() >= deadline:
            raise AssertionError('Did not reach intended queue state: ' + str(result))
        time.sleep(0.015)


class CommandRetries(ExpressCase):
    def setUp(self):
        super().setUp()
        self.f.stop()
        self.f.env.update(EXCHANGE_TRADING_INFLIGHT='8', EXCHANGE_ACCOUNT_INFLIGHT='4')
        self.f.start()
        self.buyer, self.uid, self.credentials = self.user('请求恢复买方')
        self.credit(self.buyer, 200)
        self.move(self.buyer, 'spot', 200)

    def counts(self, server=None):
        return (server or self.f).api('/staff/trading-queue', self.admin)

    def test_all_financial_audits_use_separate_slots_after_admin_authentication(self):
        self.f.api('/auth/session', want=401)
        for token, role in ((self.admin, 'admin'), (self.support, 'support')):
            user = self.f.api('/me', token)['user']
            self.assertEqual(self.f.api('/auth/session', token), {'owner': user['id'], 'role': role, 'frozen': False})
        batch = '00000000-0000-4000-8000-000000000001'
        reports = [
            '/staff/auth/device-activity/audit',
            '/staff/account-protection/audit',
            '/orders/limits/audit',
            '/spot/conditions/trailing/audit',
            '/spot/conditions/pegs/audit',
            '/orders/spot-peg/audit',
            '/orders/quote-market/audit',
            '/spot/settlements/audit',
            '/positions/settlements/audit',
            '/margin/reconciliation',
            '/margin/calls/audit',
            '/margin/topups/audit',
            '/margin/conditions/audit',
            '/spot/reductions/audit',
            '/positions/entry-exits/audit',
            '/perp/conditions/audit',
            '/staff/positions/exit-coverage/audit',
            '/c2c/reconciliation',
            '/withdrawals/reconciliation',
            '/fees/audit',
            '/insurance/audit',
            '/staff/convert/audit',
            '/staff/ledger/audit',
        ]
        uncreated = [
            '/funding/reconciliation?period=1',
            f'/positions/close-all/{batch}/audit',
            f'/orders/prevented-matches/{batch}/audit',
            f'/orders/cancel-all/{batch}/audit',
        ]
        before = self.counts()['audits']
        for path in reports + uncreated:
            with self.subTest(path=path):
                self.f.api(path, want=401)
                self.f.api(path, self.buyer, want=403)
                self.f.api(path, self.support, want=403)
                self.f.api(path, self.admin, want=(404, 422) if path in uncreated else 200)
        after = self.counts()['audits']
        self.assertEqual(
            (after['inFlight'], after['busy'], after['admitted'] - before['admitted']), (0, 0, 27)
        )

    def submit(self, body, nonce, *, server=None, want=200):
        return (server or self.f).api('/command', self.buyer, body, nonce, want=want)

    def test_both_workers_defer_new_audits_and_keep_reading_receipts_while_checkpointing(self):
        f, body, nonce = self.f, buy('1100'), key()
        order = self.submit(body, nonce)
        with second_service(f) as peer, closing(sqlite3.connect(f.db)) as write:
            write.execute('CREATE TABLE checkpoint_fixture(payload BLOB)')
            write.commit()
            nodes = (f, peer)
            with closing(sqlite3.connect(f.db)) as previous:
                previous.execute('BEGIN')
                self.assertEqual(previous.execute('SELECT count(*) FROM checkpoint_fixture').fetchone(), (0,))
                write.execute('INSERT INTO checkpoint_fixture VALUES(zeroblob(34603008))')
                write.commit()
                for node in nodes:
                    until(lambda: self.counts(node)['wal'], lambda w: w['bytes'] >= w['auditThreshold'], 8)
                    node.api('/staff/ledger/audit', self.buyer, want=403)
                    busy = node.api('/staff/ledger/audit', self.admin, want=429)
                    self.assertEqual((busy['reason'], busy['retryAfterMs']), ('walCheckpoint', 1000))
                    self.assertEqual(self.submit(body, nonce, server=node), order)
                cancelled = f.cmd(self.buyer, 'cancel_order', id=order['id'])
                self.assertTrue(cancelled['ok'])
                self.assertEqual(previous.execute('SELECT count(*) FROM checkpoint_fixture').fetchone(), (0,))
            for node in nodes:
                stats = until(lambda: self.counts(node)['wal'], lambda w: w['bytes'] < w['auditThreshold'], 8)
                self.assertGreaterEqual(stats['deferredAudits'], 1)
                self.assertEqual(node.api('/staff/ledger/audit', self.admin)['mismatches'], 0)
            self.assertGreater(sum(self.counts(node)['wal']['checkpoints'] for node in nodes), 0)
            self.assertEqual(write.execute('SELECT length(payload) FROM checkpoint_fixture').fetchone(), (34603008,))
        self.assertEqual(self.wallet(self.buyer, 'spot'), 200)

    def test_inflight_duplicates_leave_new_and_reducing_slots_available(self):
        f, body, nonce = self.f, buy('1100'), key()
        old = self.submit(buy(), key())
        with ThreadPoolExecutor(10) as pool:
            with held_writer(f):
                leader = pool.submit(self.submit, body, nonce)
                until(self.counts, lambda q: q['inFlight'] == 1)
                retries = [pool.submit(self.submit, body, nonce) for _ in range(4)]
                joined = until(self.counts, lambda q: q['waitingReplays'] == 4)
                self.assertEqual((joined['inFlight'], joined['joined'], joined['waitingOrders']), (1, 4, 0))
                limited = self.submit(body, nonce, want=429)
                self.assertEqual((limited['code'], limited['scope']), ('TRADE_QUEUE_BUSY', 'account'))
                fresh = pool.submit(self.submit, buy('1200'), key())
                cancel = pool.submit(self.submit, dict(kind='cancel_order', id=old['id']), key())
                until(self.counts, lambda q: q['inFlight'] == 3 and q['waitingReductions'] == 1)
            ack = leader.result()
            self.assertTrue(all(j.result() == ack for j in retries))
            self.assertNotEqual(fresh.result()['id'], ack['id'])
            cancel.result()
        self.assertEqual(self.wallet(self.buyer, 'spot', field='held'), 23)
        q = self.counts()
        self.assertEqual((q['waitingReplays'], q['inFlight'], q['joined'], q['replayBusy']), (0, 0, 4, 1))
        self.assertEqual(command(f, 'audit-wallets')['mismatches'], 0)

    def test_rejected_shared_order_can_be_retried_after_funding_across_two_services(self):
        body, nonce = {**buy(), 'quantity': '0.25'}, key()
        with second_service(self.f) as peer, ThreadPoolExecutor(10) as pool:
            with held_writer(self.f):
                jobs = []
                for server in (self.f, peer):
                    jobs.extend(
                        pool.submit(self.submit, body, nonce, server=server, want=422) for _ in range(3)
                    )
                for server in (self.f, peer):
                    until(lambda: self.counts(server), lambda q: q['waitingReplays'] == 2)
            errors = [j.result() for j in jobs]
            self.assertTrue(all(e == errors[0] for e in errors))
            self.assertIn('余额', errors[0]['error'])
            self.assertEqual(self.wallet(self.buyer, 'spot', field='held'), 0)
            self.credit(self.buyer, 100)
            self.move(self.buyer, 'spot', 100)
            out = self.submit(body, nonce, server=peer)
            self.assertEqual(self.submit(body, nonce), out)
            self.assertEqual(self.wallet(self.buyer, 'spot', field='held'), 250)
            for server in (self.f, peer):
                self.assertEqual(self.counts(server)['waitingReplays'], 0)

    def test_intent_fingerprint_and_account_isolate_same_command_number(self):
        other, _, _ = self.user('并发不同买家')
        self.credit(other, 50)
        self.move(other, 'spot', 50)
        nonce = key()
        with ThreadPoolExecutor(8) as pool:
            with held_writer(self.f):
                job = pool.submit(self.submit, buy('1000'), nonce)
                until(self.counts, lambda q: q['inFlight'] == 1)
                twin = pool.submit(self.submit, buy('1000'), nonce)
                changed = pool.submit(self.submit, buy('1100'), nonce, want=422)
                unrelated = pool.submit(self.f.api, '/command', other, buy('1100'), nonce)
                until(self.counts, lambda q: q['inFlight'] == 3 and q['waitingReplays'] == 1)
            self.assertEqual(twin.result(), job.result())
            self.assertNotEqual(unrelated.result()['id'], job.result()['id'])
            self.assertIn('不同请求', changed.result()['error'])
        self.assertEqual(
            (self.wallet(self.buyer, 'spot', field='held'), self.wallet(other, 'spot', field='held')),
            (10, 11),
        )

    def test_three_payment_rails_create_pay_and_release_replay_without_another_write(self):
        f = self.f
        seller, _ = self.merchant('入账商家')
        ad = self.ad(seller, '7', rails=('bank', 'alipay', 'wechat'))
        posted = []
        for channel in ('bank', 'alipay', 'wechat'):
            create = dict(kind='p2p_order', ad=ad, channel=channel, quantity='2')
            nonce = key()
            order = self.submit(create, nonce)
            posted.append((self.buyer, create, nonce, order))
            paid = dict(
                kind='p2p_step', id=order['id'], step='paid', payerReference='VERIFIED-' + order['id']
            )
            nonce = key()
            posted.append((self.buyer, paid, nonce, self.submit(paid, nonce)))
            release = dict(kind='p2p_step', id=order['id'], step='release')
            nonce = key()
            grant = f.release_proof(seller, order['id'], nonce)
            ack = f.api('/command', seller, {**release, 'verification': grant}, nonce)
            posted.append((seller, release, nonce, ack))
        with second_service(f) as peer, ThreadPoolExecutor(12) as pool:
            with held_writer(f):
                jobs = [
                    pool.submit((f if i % 2 else peer).api, '/command', user, data, n)
                    for i, (user, data, n, _) in enumerate(posted)
                ]
                for j, (_, _, _, receipt) in zip(jobs, posted):
                    self.assertEqual(j.result(timeout=2), receipt)
        self.assertEqual(
            (self.wallet(self.buyer), self.wallet(seller, 'merchant_bond', field='held')), (6, 100)
        )
        self.assertEqual(self.audit()['summary']['mismatches'], 0)

    def test_historical_c2c_projection_backfills_once_and_keeps_old_receipt(self):
        f = self.f
        seller, _ = self.merchant('旧版收款商家')
        ad = self.ad(seller, '7', rails=('alipay',))
        body = dict(kind='p2p_order', ad=ad, channel='alipay', quantity='2')
        n = key()
        ack = self.submit(body, n)
        with closing(sqlite3.connect(f.db)) as db, db:
            db.execute('DELETE FROM c2c_operations WHERE uid=? AND nonce=?', (self.uid, n))
        with second_service(f) as peer, ThreadPoolExecutor(6) as pool:
            self.assertTrue(
                all(
                    v == ack
                    for v in pool.map(lambda i: self.submit(body, n, server=f if i % 2 else peer), range(6))
                )
            )
            with held_writer(f):
                self.assertEqual(pool.submit(self.submit, body, n, server=peer).result(timeout=2), ack)
        with closing(sqlite3.connect(f.db)) as db:
            row = db.execute(
                'SELECT at_ms,order_id,status FROM c2c_operations WHERE uid=? AND nonce=?', (self.uid, n)
            ).fetchall()
            self.assertEqual(row, [(0, ack['id'], 'posted')])
            self.assertEqual(
                db.execute('SELECT count(*) FROM p2p_orders WHERE buyer=?', (self.uid,)).fetchone(), (1,)
            )

    def test_inconsistent_historical_c2c_index_never_acknowledges_a_different_target(self):
        f = self.f
        seller, _ = self.merchant('回执一致性')
        ad = self.ad(seller, '7', rails=('bank',))
        body = dict(kind='p2p_order', ad=ad, channel='bank', quantity='2')
        n = key()
        original = self.submit(body, n)
        with closing(sqlite3.connect(f.db)) as db:
            with db:
                db.execute(
                    "UPDATE c2c_operations SET target='stale-reference' WHERE uid=? AND nonce=?",
                    (self.uid, n),
                )
            try:
                with held_writer(f), ThreadPoolExecutor(1) as pool:
                    error = pool.submit(self.submit, body, n, want=422).result(timeout=2)
                    self.assertIn('回执与原始操作不一致', error['error'])
            finally:
                with db:
                    db.execute(
                        'UPDATE c2c_operations SET target=? WHERE uid=? AND nonce=?', (ad, self.uid, n)
                    )
        self.assertEqual(self.submit(body, n), original)
        self.assertEqual(self.audit()['summary']['mismatches'], 0)

    def test_current_session_required_for_transfer_replay_during_normal_ledger_write(self):
        f = self.f
        body = {'kind': 'transfer', 'asset': 'USDT', 'quantity': '3', 'from': 'spot', 'to': 'funding'}
        nonce = key()
        ack = self.submit(body, nonce)
        device = new_device()
        self.assertEqual(f.api('/login', data=self.credentials, device=device), {'step': 'verify_device'})
        proof = f.email_proof('device', self.credentials, device)
        token = f.api('/login', data={**self.credentials, **proof}, device=device)['token']
        with second_service(f) as peer, ThreadPoolExecutor(6) as pool:
            with held_writer(f):
                for s in (f, peer):
                    s.api('/auth/session', self.buyer, want=401)
                    self.assertEqual(s.api('/auth/session', token, device=device),
                                     {'owner': self.uid, 'role': 'customer', 'frozen': False})
                    stale = pool.submit(s.api, '/command', self.buyer, body, nonce, want=401)
                    current = pool.submit(s.api, '/command', token, body, nonce, device=device)
                    reused = pool.submit(
                        s.api, '/command', token, {**body, 'quantity': '4'}, nonce, want=422, device=device
                    )
                    self.assertEqual(current.result(timeout=2), ack)
                    self.assertIn('登录', stale.result(timeout=2)['error'])
                    self.assertIn('不同请求', reused.result(timeout=2)['error'])
        f.cmd(self.admin, 'user_control', target=self.uid, field='frozen', value=True, reason='核对设备会话状态')
        self.assertTrue(f.api('/auth/session', token, device=device)['frozen'])
        self.assertEqual(command(f, 'audit-wallets')['mismatches'], 0)
