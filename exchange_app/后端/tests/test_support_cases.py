"""Support receipts, live queues, private read markers and replay over the public HTTP routes."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode
import json
import re
import sqlite3
import subprocess
import uuid

from fixture import BIN
from native_fixture import NativeFixture
from payout_fixture import PayoutRPC, DEST
from test_c2c_express import ExpressCase


class SupportCases(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.uid, self.creds = self.user('support-owner')
        self.b, self.bid, _ = self.user('support-peer')
        self.credit(self.a, 300)
        self.transfer = self.move(self.a, 'spot', 100)['id']

    def db(self):
        return sqlite3.connect(self.f.db, timeout=10)

    def key(self, kind='transfer', oid=None, **parts):
        return {'type': kind, 'id': oid or self.transfer, **parts}

    def ticket(self, key=None, text='核对资金记录', token=None, nonce=None, want=200):
        return self.f.cmd(
            token or self.a, 'ticket', receipt=key or self.key(), body=text, nonce=nonce, want=want
        )

    def messages(self, tid, token=None, want=200, **kw):
        return self.f.api('/tickets/' + tid + '/messages', token or self.a, want=want, **kw)

    def inbox(self, token=None, want=200, **kw):
        return self.f.api('/tickets/inbox?' + urlencode(kw), token or self.a, want=want)

    def mark(self, tid, seq, token=None, want=200):
        return self.f.api('/tickets/' + tid + '/read', token or self.a, {'seq': seq}, want=want)

    def audit(self):
        self.f.cli('audit-support')

    def test_transfer_is_drawn_from_both_legs_and_support_must_claim(self):
        preview = self.f.api('/tickets/receipt', self.a, self.key())
        f = preview['current']
        self.assertEqual(
            (f['amount'], f['asset'], f['from'], f['to'], preview['ticket']),
            ('100', 'USDT', 'funding', 'spot', None),
        )
        self.f.api('/tickets/receipt', self.b, self.key(), want=422)
        self.ticket(token=self.b, want=422)
        self.f.api('/tickets/receipt', self.support, self.key(), want=422)
        forged = {**self.key(), 'amount': '5000'}
        self.f.api('/tickets/receipt', self.a, forged, want=422)
        self.ticket(forged, want=422)
        tid = self.ticket()['id']
        pending = self.inbox(self.support, lane='waiting', include=tid)['selected']
        self.assertNotIn('核对资金记录', pending['latest'])
        hidden = self.messages(tid, self.support)
        self.assertTrue(hidden['needsClaim'])
        self.assertIsNone(hidden['caseReceipt'])
        self.assertIsNone(hidden['agentName'])
        self.assertEqual(self.messages(tid, self.admin)['caseReceipt']['current'], f)
        self.mark(tid, self.messages(tid)['messages'][0]['cursor'], self.support, want=422)
        self.f.cmd(self.support, 'claim_ticket', id=tid)
        customer_room = self.messages(tid)
        assigned = self.inbox(self.a, include=tid)['selected']
        self.assertEqual((customer_room['agent'], customer_room['agentName']), (assigned['agent'], assigned['agent_name']))
        self.assertEqual(customer_room['agentName'], '客服坐席')
        card = self.messages(tid, self.support)['caseReceipt']
        self.assertEqual((card['current'], card['initial'], card['key']), (f, f, self.key()))
        self.f.cmd(self.support, 'unclaim_ticket', id=tid)
        self.assertTrue(self.messages(tid, self.support)['needsClaim'])
        self.assertIsNone(self.messages(tid)['agentName'])
        self.assertIsNone(self.inbox(self.b, include=tid)['selected'])
        self.assertEqual(self.wallet(self.a, 'spot'), 100)
        self.audit()

    def test_racing_opens_reuse_one_ticket_and_replay_survives_service_restart(self):
        nonces = [uuid.uuid4().hex for _ in range(9)]

        def send(i):
            return self.ticket(text='核对 ' + str(i), nonce=nonces[i])

        with ThreadPoolExecutor(12) as pool:
            results = list(pool.map(send, [0] * 4 + list(range(9))))
        ids = {r['id'] for r in results}
        self.assertEqual(len(ids), 1)
        tid = ids.pop()
        self.assertEqual(len(self.messages(tid)['messages']), 9)
        self.f.stop()
        self.f.start()
        body = {'kind': 'ticket', 'receipt': self.key(), 'body': '核对 0'}
        receipt = self.f.api('/tickets/submission', self.a, body, nonces[0])['item']
        self.assertEqual(send(0), receipt)
        self.assertEqual(receipt['id'], tid)
        self.f.api('/tickets/submission', self.a, {**body, 'body': '另一项请求'}, nonces[0], want=422)
        self.assertIsNone(self.f.api('/tickets/submission', self.b, body, nonces[0])['item'])
        self.f.cmd(self.a, 'end_ticket', id=tid)
        self.assertIsNone(self.f.api('/tickets/receipt', self.a, self.key())['ticket'])
        reopened = self.ticket()
        self.assertFalse(reopened['reused'])
        self.assertNotEqual(reopened['id'], tid)
        self.assertEqual(self.messages(tid)['caseReceipt']['initial']['amount'], '100')
        self.audit()

    def test_explicit_read_receipts_require_the_displayed_room_and_advance_only(self):
        tid = self.ticket()['id']
        other = self.f.cmd(self.a, 'ticket', subject='其他', body='不同会话')['id']
        self.f.cmd(self.support, 'claim_ticket', id=tid)
        initial = self.messages(tid)
        first = initial['messages'][0]['cursor']
        self.assertEqual(initial['peerReadThrough'], '0')
        sid = self.f.cmd(self.support, 'message', id=tid, body='已收到说明')['seq']
        self.assertEqual(self.messages(tid)['peerReadThrough'], '0')
        self.mark(tid, self.messages(other)['messages'][0]['cursor'], self.support, want=422)
        self.mark(tid, str(int(sid) + 100), self.support, want=422)
        self.mark(tid, first, self.support)
        self.assertEqual(self.messages(tid)['peerReadThrough'], first)
        self.assertTrue(self.f.api('/me?inbox=paged', self.a)['supportUnread'])
        with closing(self.db()) as db:
            before = db.execute('SELECT count(*) FROM commands').fetchone()[0]
        self.mark(tid, str(sid))
        self.mark(tid, first)
        self.assertEqual(self.messages(tid, self.support)['peerReadThrough'], str(sid))
        self.assertFalse(self.f.api('/me?inbox=paged', self.a)['supportUnread'])
        self.assertEqual(self.inbox(include=tid)['selected']['unread'], 0)
        with closing(self.db()) as db:
            self.assertEqual(db.execute('SELECT count(*) FROM commands').fetchone()[0], before)
        self.audit()

    def test_deposit_identity_includes_network_and_event_index(self):
        for network in ('ERC20', 'TRC20'):
            _, txid = self.credit(self.a, 7, net=network)
            dep = next(d for d in self.me(self.a)['deposits'] if d['txid'] == txid)
            key = self.key('deposit', txid, network=network, index=dep['idx'])
            tid = self.ticket(key)['id']
            r = self.messages(tid)['caseReceipt']
            self.assertEqual(r['key'], key)
            self.assertEqual(
                (r['current']['state'], r['current']['amount'], r['current']['asset']),
                ('credited', '7', 'USDT'),
            )
            self.ticket({**key, 'index': dep['idx'] + 1}, want=422)
            self.ticket({**key, 'network': ('ERC20' if network == 'TRC20' else 'TRC20')}, want=422)
            self.ticket(key, token=self.b, want=422)
        self.audit()

    def test_opening_and_live_order_quantities_are_reconciled_against_real_fills(self):
        self.credit(self.b, 1, native=True)
        self.move(self.b, 'spot', 1, 'ETH')
        bid = self.order(self.a, 'buy', '.03', '2000')['id']
        key = self.key('order', bid)
        tid = self.ticket(key)['id']
        self.order(self.b, 'sell', '.01', '2000')
        card = self.messages(tid)['caseReceipt']
        self.assertEqual(
            (
                card['initial']['amount'],
                card['initial']['filled'],
                card['current']['filled'],
                card['current']['remaining'],
            ),
            ('0.03', '0', '0.01', '0.02'),
        )
        self.credit(self.a, 1, native=True)
        self.move(self.a, 'spot', 1, 'ETH')
        self.order(self.a, 'sell', '.02', '2000', selfTradePreventionMode='EXPIRE_BOTH')
        card = self.messages(tid)['caseReceipt']
        self.assertEqual(
            (card['current']['state'], card['current']['prevented'], card['current']['filled']),
            ('expired_in_match', '0.02', '0.01'),
        )
        self.ticket(key, token=self.b, want=422)
        self.audit()

    def test_withdrawal_confirm_refund_and_expired_unconfirmed_snapshot(self):
        native = NativeFixture(self.f)
        node = PayoutRPC(self.f, native)
        self.addCleanup(native.close)
        self.addCleanup(node.close)
        terms = dict(asset='USDT', network='ERC20', address=DEST, amount='12.345678', fee='0.5')
        r = self.f.api('/withdrawals/challenge', self.a, terms, uuid.uuid4().hex)
        wid = r['item']['id']
        key = self.key('withdrawal', wid)
        tid = self.ticket(key)['id']
        card = self.messages(tid)['caseReceipt']
        self.assertEqual(card['initial']['state'], 'verify')
        self.assertTrue(set(['address', 'raw', 'nonce', 'challenge', 'code']).isdisjoint(card['current']))
        message = (self.f.path / 'mailbox' / (r['challenge'] + '.eml')).read_text()
        proof = {'challenge': r['challenge'], 'code': re.search(r'验证码 (\d{8})', message)[1]}
        self.f.api('/withdrawals/' + wid + '/confirm', self.a, proof)
        self.assertEqual(self.messages(tid)['caseReceipt']['current']['state'], 'review')
        self.f.api('/withdrawals/' + wid + '/decision', self.a, {'action': 'cancel', 'reason': '不再提取'})
        self.assertEqual(self.messages(tid)['caseReceipt']['current']['state'], 'cancelled')
        self.credit(self.b, 50)
        r = self.f.api('/withdrawals/challenge', self.b, terms, uuid.uuid4().hex)
        wid = r['item']['id']
        tid = self.ticket(self.key('withdrawal', wid), token=self.b)['id']
        with closing(self.db()) as db, db:
            db.execute('UPDATE withdrawals SET created=created-172800 WHERE id=?', (wid,))
            db.execute('UPDATE withdrawal_codes SET expires=0 WHERE wid=?', (wid,))
        self.f.stop()
        self.f.start()
        self.wait_for(lambda: self.messages(tid, self.b)['caseReceipt']['current'] is None, 75)
        self.assertEqual(self.messages(tid, self.b)['caseReceipt']['initial']['state'], 'verify')
        self.audit()

    def test_freeze_preserves_support_and_device_switch_invalidates_reads_and_writes(self):
        tid = self.ticket()['id']
        self.f.cmd(
            self.admin, 'user_control', target=self.uid, field='frozen', value=True, reason='测试冻结'
        )
        self.move(self.a, 'spot', 1, want=403)
        self.ticket(text='查询冻结原因')
        self.assertEqual(self.inbox(include=tid)['selected']['id'], tid)
        device = '7' * 64
        proof = self.f.email_proof('device', self.creds, device)
        new = self.f.api('/login', data={**self.creds, **proof}, device=device)['token']
        self.messages(tid, want=401)
        self.mark(tid, 1, want=401)
        self.ticket(want=401)
        self.assertEqual(self.messages(tid, new, device=device)['caseReceipt']['current']['amount'], '100')
        self.f.cmd(
            self.admin, 'user_control', target=self.uid, field='banned', value=True, reason='测试封禁'
        )
        self.messages(tid, new, want=401, device=device)
        self.audit()

    def test_snapshot_inbox_keeps_original_order_even_when_unvisited_rooms_change_lanes(self):
        ids = [self.f.cmd(self.a, 'ticket', subject='问题 ' + str(i), body='收到')['id'] for i in range(9)]
        page = self.inbox(self.support, lane='waiting', limit=3)
        self.assertEqual([t['id'] for t in page['items']], ids[-1:-4:-1])
        cursor = page['next']
        self.f.cmd(self.support, 'claim_ticket', id=ids[2])
        self.f.cmd(self.a, 'message', id=ids[3], body='后续材料')
        self.f.cmd(self.a, 'end_ticket', id=ids[1])
        new = self.f.cmd(self.b, 'ticket', subject='新问题', body='新问题')['id']
        rows = page['items'][:]
        while page['next']:
            page = self.inbox(self.support, lane='waiting', limit=3, before=page['next'])
            rows += page['items']
        self.assertEqual([t['id'] for t in rows], ids[::-1])
        self.assertEqual(next(t['state'] for t in rows if t['id'] == ids[1]), 'closed')
        fresh = self.inbox(self.support, lane='waiting')['items']
        self.assertEqual(fresh[0]['id'], new)
        self.assertNotIn(ids[2], [t['id'] for t in fresh])
        self.inbox(self.admin, lane='waiting', before=cursor, want=422)
        self.inbox(self.support, lane='all', before=cursor, want=422)
        self.inbox(lane='assigned', want=422)
        self.assertEqual(self.inbox(self.support, lane='assigned')['items'][0]['id'], ids[2])
        self.audit()

    def test_native_remainder_has_its_own_receipt_before_a_full_ledger_unit(self):
        native = NativeFixture(self.f)
        self.addCleanup(native.close)
        address = native.assign(self, self.a, 'BSC', 'case-small')
        txid = native.create('BSC', address, 1, auto=False)
        self.f.verify(self.a, 'BSC', txid)
        origin = self.f.api('/deposits/native?network=BSC', self.a)['items'][0]
        key = self.key('deposit', origin['txid'], network='BSC', index=origin['index'])
        card = self.messages(self.ticket(key)['id'])['caseReceipt']['current']
        self.assertEqual(
            (card['state'], card['amount'], card['native'], card['remainder']),
            ('remainder', '0', '0.000000000000000001', '0.000000000000000001'),
        )
        self.ticket(key, token=self.b, want=422)
        self.audit()

    def test_two_service_processes_claim_only_once_and_append_to_the_same_reference(self):
        import copy, socket
        from threading import Barrier
        from urllib.error import URLError

        with socket.socket() as s:
            s.bind(('127.0.0.1', 0))
            port = s.getsockname()[1]
        other = copy.copy(self.f)
        other.base = 'http://127.0.0.1:' + str(port)
        server = subprocess.Popen(
            [BIN, 'serve'],
            env={**self.f.env, 'EXCHANGE_BIND': '127.0.0.1:' + str(port)},
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:

            def ready():
                self.assertIsNone(server.poll())
                try:
                    return other.api('/health')['status'] == 'ok'
                except URLError:
                    return False

            self.wait_for(ready)
            gate = Barrier(2)

            def opening(instance):
                gate.wait(timeout=5)
                return instance.cmd(self.a, 'ticket', receipt=self.key(), body='并发核对')['id']

            with ThreadPoolExecutor(2) as pools:
                one, two = pools.map(opening, [other, self.f])
            self.assertEqual(one, two)
            gate = Barrier(2)

            def claiming(args):
                f, token = args
                gate.wait(timeout=5)
                return f.cmd(token, 'claim_ticket', id=one, want=(200, 422))

            with ThreadPoolExecutor(2) as pools:
                results = list(pools.map(claiming, [(other, self.support), (self.f, self.admin)]))
            self.assertEqual(sum('id' in r for r in results), 1)
            self.assertEqual(len(self.messages(one)['messages']), 2)
            self.audit()
        finally:
            server.terminate()
            server.wait(timeout=8)

    def test_legacy_upgrade_preserves_financial_data_and_backfills_all_old_conversations(self):
        a = self.f.cmd(self.a, 'ticket', subject='旧对话', body='第一条')['id']
        self.f.cmd(self.support, 'claim_ticket', id=a)
        self.f.cmd(self.support, 'message', id=a, body='客服甲')
        self.f.cmd(self.a, 'message', id=a, body='顾客乙')
        self.f.cmd(self.support, 'message', id=a, body='客服丙')
        self.f.stop()
        with closing(self.db()) as db, db:
            db.execute('PRAGMA foreign_keys=ON')
            for (name,) in db.execute(
                "SELECT name FROM sqlite_schema WHERE type='trigger' AND name LIKE 'support_%'"
            ).fetchall():
                db.execute('DROP TRIGGER ' + name)
            # This fixture predates the photo tables as well as the inbox. Removing
            # their guards alone would simulate damaged current storage.
            for table in ('support_photo_ops', 'support_photos'):
                self.assertEqual(db.execute('SELECT COUNT(*) FROM ' + table).fetchone(), (0,))
                db.execute('DROP TABLE ' + table)
            for name in (
                'support_seen',
                'support_owner_unread',
                'support_message_positions',
                'support_cases',
                'support_queue_history',
                'support_inbox',
                'support_deposits',
            ):
                db.execute('DROP TABLE ' + name)
            for i in range(330):
                t = str(uuid.uuid4())
                s = i + 1
                db.execute(
                    "INSERT INTO tickets(id,uid,state,subject,created,updated) VALUES(?,?,'closed','升级前咨询',?,?)",
                    (t, self.uid, s, s),
                )
                db.execute(
                    "INSERT INTO messages(ticket,sender,body,created) VALUES(?,?,'已结工单',?)",
                    (t, self.uid, s),
                )
            tables = [
                'tickets',
                'messages',
                'reads',
                'wallets',
                'movements',
                'orders',
                'commands',
                'deposits',
            ]
            original = {n: db.execute('SELECT * FROM ' + n + ' ORDER BY rowid').fetchall() for n in tables}
        self.f.start()
        got = self.inbox(include=a)['selected']
        self.assertEqual(got['unread'], 1)
        self.assertEqual(self.me(self.a)['supportUnread'], True)
        self.assertEqual(self.messages(a)['peerReadThrough'], '0')
        page = self.inbox(limit=19)
        items = []
        while True:
            items.extend(t['id'] for t in page['items'])
            if not page['next']:
                break
            page = self.inbox(limit=19, before=page['next'])
        self.assertEqual(len(items), 331)
        self.assertEqual(len(set(items)), 331)
        self.assertEqual(len(self.f.api('/tickets', self.a)), 250)
        self.f.stop()
        self.f.start()
        with closing(self.db()) as db:
            for n, rows in original.items():
                self.assertEqual(db.execute('SELECT * FROM ' + n + ' ORDER BY rowid').fetchall(), rows)
        self.audit()

    def test_a_failed_snapshot_rolls_back_messages_and_does_not_consume_the_operation_key(self):
        nonce = uuid.uuid4().hex
        with closing(self.db()) as db, db:
            db.execute(
                "CREATE TRIGGER case_fault BEFORE INSERT ON support_cases BEGIN SELECT RAISE(ABORT,'fixture'); END"
            )
        self.ticket(nonce=nonce, want=500)
        self.assertEqual(self.inbox()['items'], [])
        with closing(self.db()) as db, db:
            self.assertEqual(db.execute('SELECT count(*) FROM messages').fetchone()[0], 0)
            db.execute('DROP TRIGGER case_fault')
        tid = self.ticket(nonce=nonce)['id']
        self.assertEqual(self.messages(tid)['caseReceipt']['current']['amount'], '100')
        with closing(self.db()) as db, db:
            db.execute('UPDATE support_message_positions SET sender_position=sender_position+1')
        result = subprocess.run([BIN, 'audit-support'], env=self.f.env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertGreater(json.loads(result.stdout)['messages'], 0)

    def test_record_picker_finds_old_transfers_by_id_after_recent_wallet_history_rolls_off(self):
        expected = [self.transfer]
        for _ in range(107):
            expected.append(self.move(self.a, 'spot', '.01')['id'])
        self.assertTrue(all(x['ref'] != self.transfer for x in self.me(self.a)['movements']))

        def records(**kw):
            return self.f.api('/tickets/records?' + urlencode(kw), self.a)

        first = records(type='transfer', limit=11)
        self.assertEqual(len(first['items']), 11)
        self.move(self.a, 'spot', 1)
        got = []
        page = first
        while True:
            got += [t['key']['id'] for t in page['items']]
            if not page['next']:
                break
            page = records(type='transfer', limit=11, before=page['next'])
        self.assertEqual(got, expected[::-1])
        self.assertEqual(records(type='transfer', reference=self.transfer)['items'][0]['amount'], '100')
        self.assertEqual(
            self.f.api('/tickets/records?type=transfer&reference=' + self.transfer, self.b)['items'], []
        )
        self.f.api('/tickets/records?type=order&before=' + first['next'], self.a, want=422)
        self.f.api('/tickets/records?type=transfer&before=' + first['next'], self.b, want=422)
        self.f.api(
            '/tickets/records?type=transfer&reference=' + self.transfer + '&before=' + first['next'],
            self.a,
            want=422,
        )
        self.f.api('/tickets/records?type=transfer', self.support, want=422)
        self.audit()

    def test_record_picker_separates_native_and_token_events_and_reports_chain_holds(self):
        native = NativeFixture(self.f)
        self.addCleanup(native.close)
        address = native.assign(self, self.a, 'BSC', 'case-picker')
        txid = native.create('BSC', address, 1, auto=False)
        self.f.verify(self.a, 'BSC', txid)
        _, token_hash = self.credit(self.a, 3, net='TRC20')
        rows = self.f.api('/tickets/records?type=deposit', self.a)['items']
        self.assertEqual(
            {r['key']['id'] for r in rows if r['key']['id'] in (txid, token_hash)}, {txid, token_hash}
        )
        (dust,) = self.f.api('/tickets/records?type=deposit&reference=' + txid, self.a)['items']
        self.assertEqual((dust['key']['index'], dust['state'], dust['amount']), (-1, 'remainder', '0'))
        case = self.ticket(dust['key'])['id']
        with closing(self.db()) as db, db:
            db.execute(
                "INSERT INTO native_account_holds(network,uid,height) VALUES('BSC',?,1)", (self.uid,)
            )
        card = self.messages(case)['caseReceipt']
        self.assertFalse(card['initial']['chainReview'])
        self.assertTrue(card['current']['chainReview'])
        self.audit()

    def test_scoped_staff_view_does_not_change_receipt_ownership(self):
        tid = self.ticket()['id']
        self.assertEqual(self.inbox(self.admin, scope='mine', include=tid)['items'], [])
        self.assertIsNone(self.inbox(self.support, scope='mine', include=tid)['selected'])
        self.assertIsNotNone(self.inbox(self.admin, scope='staff', include=tid)['selected'])
        self.inbox(self.a, scope='staff', want=403)
        self.f.api('/tickets/inbox?limit=invalid', self.a, want=422)
