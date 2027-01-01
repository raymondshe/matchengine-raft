"""Verified counterparty feedback, privacy, concurrent revisions, moderation and wallet isolation."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
import sqlite3
import uuid

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_email_security import new_device
from test_ledger_recovery import command


class Feedback(ExpressCase):
    def setUp(self):
        super().setUp()
        self.shop, self.merchant_id = self.merchant('feedback-shop')
        self.customer, self.buyer_id, self.credentials = self.user('feedback-customer')
        self.outsider, self.other, _ = self.user('feedback-outsider')
        self.ad_id = self.ad(self.shop, '7', rails=('alipay', 'bank', 'wechat'))

    def order(self, rail='bank', state='filled'):
        order = self.f.cmd(self.customer, 'p2p_order', ad=self.ad_id, quantity='2', channel=rail)['id']
        if state != 'pending':
            self.f.cmd(self.customer, 'p2p_step', id=order, step='paid', payerReference='EXTERNAL-' + order)
        if state == 'filled':
            self.f.release(self.shop, order)
        if state == 'disputed':
            self.f.cmd(self.customer, 'p2p_step', id=order, step='dispute', reason='核对已付款订单')
        return order

    def post(self, who, action, *, server=None, want=200, nonce=None, **body):
        return (server or self.f).cmd(
            who, 'c2c_feedback_' + action, want=want, nonce=nonce or uuid.uuid4().hex, **body
        )

    def rate(self, order, who=None, expected='0', **fields):
        defaults = dict(rating='positive', anonymous=True, text='付款后及时放币', tags=['fast_release'])
        return self.post(who or self.customer, 'write', order=order, expected=expected, **(defaults | fields))

    def listing(self, subject=None, suffix=''):
        return self.f.api('/c2c/feedback/profiles/' + (subject or self.merchant_id) + suffix)

    def mine(self, order, who=None):
        return self.f.api('/c2c/feedback/orders/' + order, who or self.customer)

    def test_real_counterparties_and_anonymous_list_do_not_disclose_an_order_or_private_identity(self):
        order = self.order('alipay', 'pending')
        self.assertFalse(self.mine(order)['eligible'])
        self.rate(order, want=422)
        self.f.api('/c2c/feedback/orders/' + order, self.outsider, want=404)
        self.rate(order, self.outsider, want=404)
        self.f.api('/c2c/feedback/received', want=401)
        self.f.cmd(self.customer, 'p2p_step', id=order, step='paid')
        self.assertFalse(self.mine(order)['eligible'])
        self.f.release(self.shop, order)
        baseline = self.wallet(self.customer)
        result = self.rate(order)
        public = self.listing()
        row = public['items'][0]
        for secret in (order, self.buyer_id, 'feedback-customer', 'EXTERNAL-', 'expected', 'ticket'):
            self.assertNotIn(secret, json.dumps(public, ensure_ascii=False))
        self.assertIsNone(row['nickname'])
        self.assertEqual(public['score'], dict(positive=1, negative=0))
        self.assertIsNone(self.mine(order, self.shop)['mine'])
        self.assertEqual(self.mine(order)['mine']['id'], result['feedback'])
        self.rate(order, self.shop, anonymous=False, tags=['fast_payment'])
        self.assertEqual(self.listing(self.buyer_id)['items'][0]['nickname'], 'feedback-shop')
        self.assertEqual(
            self.f.api('/c2c/market?owner=' + self.merchant_id)['shop']['feedbackScore'], public['score']
        )
        self.assertEqual(self.wallet(self.customer), baseline)
        self.assertEqual(self.audit()['summary']['feedbackDifferences'], 0)

    def test_verified_device_replacement_revokes_private_feedback_and_command_replays_on_both_services(self):
        order = self.order('wechat')
        path = '/c2c/feedback/orders/' + order
        data = dict(
            kind='c2c_feedback_write',
            order=order,
            expected='0',
            rating='positive',
            anonymous=True,
            text='已确认到账',
            tags=['smooth'],
        )
        nonce = uuid.uuid4().hex
        receipt = self.f.api('/command', self.customer, data, nonce)
        appeal = self.post(
            self.shop,
            'appeal',
            feedback=receipt['feedback'],
            expected=receipt['revision'],
            reason='请核对本单的沟通记录',
        )
        wallets = self.me(self.customer)['wallets']
        device = new_device()
        with second_service(self.f) as peer:
            self.assertEqual(
                peer.api('/login', data=self.credentials, device=device), {'step': 'verify_device'}
            )
            proof = self.f.email_proof('device', self.credentials, device)
            token = peer.api('/login', data={**self.credentials, **proof}, device=device)['token']
            for server in (self.f, peer):
                server.api(path, self.customer, want=401)
                server.api('/command', self.customer, data, nonce, want=401)
                server.api(path, token, want=401)
                current = server.api(path, token, device=device)
                self.assertEqual(
                    (current['owner'], current['mine']['expected']), (self.buyer_id, appeal['revision'])
                )
                self.assertEqual(server.api('/command', token, data, nonce, device=device), receipt)
            revised = {**data, 'expected': appeal['revision'], 'text': '已与对方核对到账及沟通记录'}
            key = uuid.uuid4().hex
            self.f.api('/command', self.customer, revised, key, want=401)
            result = peer.api('/command', token, revised, key, device=device)
            self.assertEqual(result['feedback'], receipt['feedback'])
            self.assertEqual(self.f.api('/me', token, device=device)['wallets'], wallets)
        self.assertEqual(self.f.api('/c2c/feedback/appeals', self.shop)['items'][0]['state'], 'superseded')
        self.assertEqual(self.listing()['score'], dict(positive=1, negative=0))
        self.assertEqual(self.audit()['summary']['feedbackDifferences'], 0)

    def test_dispute_and_two_workers_only_accept_one_new_revision_for_an_order(self):
        order = self.order('wechat', 'disputed')
        body = dict(
            kind='c2c_feedback_write',
            order=order,
            expected='0',
            rating='negative',
            anonymous=True,
            text='双方核对账单沟通等待时间过长',
            tags=['no_response'],
        )
        nonce = uuid.uuid4().hex
        with second_service(self.f) as peer, ThreadPoolExecutor(8) as pool:
            values = list(
                pool.map(
                    lambda i: (peer if i % 2 else self.f).api('/command', self.customer, body, nonce),
                    range(12),
                )
            )
            self.assertTrue(all(v == values[0] for v in values))
            first = values[0]

            def edit(i):
                return (peer if i % 2 else self.f).api(
                    '/command',
                    self.customer,
                    body | dict(expected=first['revision'], text='核对付款到账过程花费较长时间' + str(i)),
                    uuid.uuid4().hex,
                    (200, 409),
                )

            replies = list(pool.map(edit, range(10)))
            self.assertEqual(sum(r.get('action') == 'write' for r in replies), 1)
        self.assertEqual(self.listing()['score'], dict(positive=0, negative=1))
        self.assertEqual(self.f.api('/c2c/orders/' + order, self.customer)['state'], 'disputed')
        self.assertEqual(self.audit()['summary']['feedbackDifferences'], 0)

    def test_reply_edit_delete_republish_and_page_only_show_the_current_content(self):
        orders = [self.order(r) for r in ('bank', 'wechat', 'alipay')]
        first, second, third = [self.rate(o) for o in orders]
        start = self.listing(suffix='?limit=1')
        self.assertEqual(start['next'], third['feedback'])
        reply = self.post(
            self.shop, 'reply', feedback=first['feedback'], expected=first['revision'], text='感谢您的反馈'
        )
        self.assertEqual(self.listing()['items'][-1]['reply'], '感谢您的反馈')
        self.post(
            self.outsider,
            'reply',
            feedback=first['feedback'],
            expected=reply['revision'],
            text='代答',
            want=404,
        )
        changed = self.rate(
            orders[0],
            expected=reply['revision'],
            rating='negative',
            anonymous=False,
            tags=[],
            text='后来联系客服核对到账花费了更多时间',
        )
        neg = self.listing(suffix='?rating=negative')['items'][0]
        self.assertIsNone(neg['reply'])
        self.assertEqual(neg['nickname'], 'feedback-customer')
        self.rate(orders[0], expected=reply['revision'], want=409)
        deleted = self.post(self.customer, 'delete', order=orders[0], expected=changed['revision'])
        self.assertEqual(self.listing()['score'], dict(positive=2, negative=0))
        self.assertEqual(
            self.listing(suffix='?before=' + start['next'])['items'][0]['id'], second['feedback']
        )
        self.assertEqual(self.rate(orders[0], expected=deleted['revision'])['feedback'], first['feedback'])
        self.assertEqual(command(self.f, 'audit-c2c')['summary']['feedbackDifferences'], 0)

    def test_appeal_is_private_version_bound_and_visible_to_the_assigned_agent(self):
        o = self.order()
        f = self.rate(o, rating='negative', text='双方一直没有就约定时间沟通一致', tags=['terms'])
        report = self.post(
            self.shop,
            'appeal',
            feedback=f['feedback'],
            expected=f['revision'],
            reason='请核查订单约定与聊天记录',
        )
        self.f.api('/c2c/feedback/appeals?scope=desk', self.outsider, want=403)
        self.assertNotIn('appeal', json.dumps(self.listing()))
        pending = self.f.api('/c2c/feedback/appeals?scope=desk', self.support)['items'][0]
        self.assertIsNone(pending['reason'])
        self.assertNotIn('order', pending)
        mine = self.f.api('/c2c/feedback/appeals', self.shop)['items'][0]
        self.assertNotIn('order', mine)
        self.assertNotIn(self.buyer_id, json.dumps(mine))
        verdict = dict(
            feedback=f['feedback'],
            appeal=report['revision'],
            expected=report['revision'],
            reason='已核实本版评价披露无关内容',
        )
        self.post(self.support, 'remove', **verdict, want=403)
        self.f.cmd(self.support, 'claim_ticket', id=report['ticket'])
        self.f.cmd(self.support, 'message', id=report['ticket'], body='已开始复核')
        self.assertEqual(self.f.api('/c2c/feedback/appeals?scope=desk', self.support)['items'][0]['order'], o)
        result = self.post(self.support, 'remove', **verdict)
        self.post(self.admin, 'keep', **verdict, want=409)
        room = self.f.api('/tickets/' + report['ticket'] + '/messages', self.shop)
        self.assertNotIn('serviceQuality', room)
        self.assertEqual(self.listing()['items'], [])
        self.assertEqual(self.listing()['score'], dict(positive=0, negative=0))
        self.assertEqual(self.mine(o)['mine']['state'], 'removed')
        self.rate(o, expected=result['revision'], want=422)
        self.assertEqual(
            self.f.api('/c2c/feedback/appeals', self.shop)['items'][0]['decision'], verdict['reason']
        )
        self.assertEqual(self.audit()['summary']['feedbackDifferences'], 0)

    def test_revised_feedback_supersedes_request_and_upheld_rating_is_counted_once(self):
        o = self.order()
        r = self.rate(o)
        case = self.post(
            self.shop, 'appeal', feedback=r['feedback'], expected=r['revision'], reason='请核对原来的内容'
        )
        edit = self.rate(o, expected=case['revision'], text='已与客户沟通解决')
        cases = self.f.api('/c2c/feedback/appeals', self.shop)['items']
        self.assertEqual(cases[0]['state'], 'superseded')
        self.post(
            self.admin,
            'remove',
            feedback=r['feedback'],
            expected=edit['revision'],
            appeal=case['revision'],
            reason='上一版案件',
            want=422,
        )
        case2 = self.post(
            self.shop, 'appeal', feedback=r['feedback'], expected=edit['revision'], reason='复核新内容'
        )
        self.post(
            self.admin,
            'keep',
            feedback=r['feedback'],
            expected=case2['revision'],
            appeal=case2['revision'],
            reason='已核对交易经过，保留评价',
        )
        self.assertEqual(self.listing()['score'], dict(positive=1, negative=0))
        self.assertEqual(self.audit()['summary']['feedbackDifferences'], 0)
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute('UPDATE c2c_feedback_totals SET positive=positive+1')
            db.commit()
        self.assertGreater(self.audit()['summary']['feedbackDifferences'], 0)
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute('UPDATE c2c_feedback_totals SET positive=positive-1')
            db.commit()

    def test_cancelled_unpaid_order_invalid_tags_and_brief_negative_reviews_do_not_publish(self):
        o = self.order(state='pending')
        self.f.cmd(self.customer, 'p2p_step', id=o, step='cancel', cancelReason='buyer_payment', unpaid=True)
        self.rate(o, want=422)
        x = self.order()
        for values in [
            dict(text='太慢', rating='negative', tags=[]),
            dict(tags=['slow_payment']),
            dict(tags=['fast_release', 'fast_release']),
            dict(anonymous='true'),
            dict(text='x' * 501),
        ]:
            self.rate(x, want=422, **values)
        self.assertEqual(self.listing()['items'], [])

    def test_evidence_is_private_deduplicated_and_decision_requires_the_reviewed_images(self):
        import base64
        from urllib.request import Request, urlopen
        from urllib.error import HTTPError
        from test_c2c_reviews import receipt_png

        order = self.order()
        first = self.rate(order)
        case = self.post(
            self.shop,
            'appeal',
            feedback=first['feedback'],
            expected=first['revision'],
            reason='原聊天记录供核查',
        )
        root = '/c2c/feedback/appeals/' + case['revision'] + '/evidence'

        def upload(who, color, status=200):
            picture = receipt_png(color)
            headers = self.f.request_headers(root, 'POST', picture, who)
            req = Request(self.f.base + '/api' + root, data=picture,
                          headers={**headers, 'Content-Type': 'image/png'})
            try:
                r = urlopen(req, timeout=8)
            except HTTPError as exc:
                r = exc
            with r:
                self.assertEqual(r.status, status)
                return json.load(r)

        upload(self.customer, 20, 404)
        upload(self.admin, 20, 404)
        image = upload(self.shop, 80)
        self.assertEqual(upload(self.shop, 80), image)
        path = root + '/' + image['id']
        self.f.api(path, self.customer, want=404)
        self.f.api(path, self.support, want=404)
        self.f.cmd(self.support, 'claim_ticket', id=case['ticket'])
        stored = self.f.api(path, self.shop)
        self.assertEqual(stored['base64'], self.f.api(path, self.support)['base64'])
        jpg = base64.b64decode(stored['base64'])
        self.assertTrue(jpg.startswith(b'\xff\xd8'))
        self.assertNotIn(b'integration-private-metadata', jpg)
        verdict = dict(
            appeal=case['revision'],
            feedback=case['feedback'],
            expected=case['revision'],
            reason='已单独核验本案凭证',
        )
        upload(self.shop, 130)
        self.post(self.support, 'keep', **verdict, evidenceHead=image['id'], want=409)
        current = self.f.api('/c2c/feedback/appeals?scope=desk', self.support)['items'][0]
        self.assertEqual(len(current['evidence']), 2)
        self.post(self.support, 'keep', **verdict, evidenceHead=current['evidenceHead'])
        upload(self.shop, 160, 422)
        self.assertEqual(self.f.api(path, self.shop)['base64'], stored['base64'])
        self.assertEqual(self.audit()['summary']['feedbackDifferences'], 0)

    def test_hall_minimum_positive_rate_uses_exact_votes_and_is_bound_to_the_page_cursor(self):
        def book(q=''):
            return self.f.api('/c2c/market?side=buy' + q)

        self.assertFalse(book('&minPositive=1')['items'])
        orders = [self.order() for _ in range(3)]
        for o in orders[:2]:
            self.rate(o)
        self.rate(orders[2], rating='negative', text='核对付款和订单信息花了很长时间', tags=[])
        self.ad(self.shop, '8')
        page = book('&minPositive=66&limit=1')
        self.assertEqual(
            (page['minPositive'], page['items'][0]['feedbackScore']), (66, dict(positive=2, negative=1))
        )
        self.assertIsNotNone(page['next'])
        self.assertFalse(book('&minPositive=67')['items'])
        self.f.api('/c2c/market?minPositive=65&cursor=' + page['next'], want=422)
        self.f.api('/c2c/market?minPositive=101', want=422)
        self.assertEqual(self.audit()['summary']['feedbackDifferences'], 0)
