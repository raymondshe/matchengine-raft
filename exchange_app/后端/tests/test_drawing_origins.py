"""Immutable chart drawing anchors from order admission through fills and support."""

from contextlib import closing
from decimal import Decimal
from pathlib import Path
import sqlite3
import time
import uuid

from test_platform import PlatformCase


class DrawingOrigins(PlatformCase):
    def setUp(self):
        self.buyer, self.uid, _ = self.user('画线买方')
        self.credit(self.buyer, 50)
        self.move(self.buyer, 'spot', 50)
        self.at = int(time.time() // 60 * 60 - 60) * 1000
        self.origin = dict(
            symbol='ETHUSDT',
            source='venue-spot',
            interval='1m',
            openTime=self.at,
            field='drawing',
            price='2005',
            drawing=dict(tool='segment', point=1, atMs=self.at + 12_000),
        )
        self.body = dict(
            venue='spot',
            wallet='spot',
            symbol='ETH',
            side='buy',
            type='limit',
            price='2005',
            quantity='0.005',
        )

    def reconcile(self):
        a = self.f.api('/orders/limits/audit', self.admin)
        self.assertEqual((a['mismatches'], a['drawingDifferences']), (0, 0))
        return a['drawingOrders']

    def test_each_order_seeks_its_receipt_without_scanning_the_account_history(self):
        source = Path(__file__).resolve().parents[1] / 'src'
        queries = [
            ('order_records/staff_orders.sql', 'chart_drawing_receipts'),
            ('order_records/drawing_receipts.sql', 'chart_drawing_receipts'),
            ('trade/balance_size/receipts.sql', 'balance_size_receipts'),
        ]
        with closing(sqlite3.connect(self.f.db)) as db:
            for file, index in queries:
                with self.subTest(file=file):
                    plan = db.execute('EXPLAIN QUERY PLAN ' + (source / file).read_text()).fetchall()
                    self.assertTrue(
                        any('SEARCH x USING INDEX ' + index + ' (<expr>=?)' in row[-1] for row in plan), plan
                    )

    def test_filled_anchor_support_and_receipt_survive_restart(self):
        previous = self.reconcile()
        seller, _, _ = self.user('画线对手')
        self.credit(seller, '.01', native=True)
        self.move(seller, 'spot', '.01', 'ETH')
        self.order(seller, 'sell', '.003', '1999')
        self.order(seller, 'sell', '.004', '2000')
        nonce = uuid.uuid4().hex
        ticket = {**self.body, 'chartPrice': self.origin}
        result = self.f.cmd(self.buyer, 'order', nonce=nonce, **ticket)
        self.assertEqual(
            (result['state'], result['filled'], result['chartPrice']), ('filled', '0.005', self.origin)
        )
        self.assertEqual(self.wallet(self.buyer, 'spot'), Decimal('40.003'))
        self.assertEqual(self.f.cmd(self.buyer, 'order', nonce=nonce, **ticket), result)
        self.f.stop()
        self.f.start()
        lookup = self.f.api(
            '/orders/requests/receipt', self.buyer, data={'kind': 'order', **ticket}, nonce=nonce
        )
        self.assertEqual(lookup['item'], result)
        detail = self.f.api('/orders/receipt?order=' + result['id'], self.buyer)['detail']
        self.assertEqual(detail['chartPrice'], self.origin)
        staff_row = next(row for row in self.f.api('/staff/orders', self.admin) if row['id'] == result['id'])
        self.assertEqual(staff_row['drawingOrigin'], self.origin)
        self.f.api('/staff/orders', self.support, want=403)

        self.f.api('/orders/receipt?order=' + result['id'], seller, want=422)
        case = self.f.cmd(
            self.buyer, 'ticket', receipt=dict(type='order', id=result['id']), body='核对成交与原始画线'
        )['id']
        self.f.cmd(self.support, 'claim_ticket', id=case)
        for token in [self.buyer, self.support, self.admin]:
            proof = self.f.api('/tickets/' + case + '/messages', token)['caseReceipt']
            self.assertEqual(proof['initial']['drawingOrigin'], self.origin)
            self.assertEqual(proof['current']['drawingOrigin'], self.origin)
        self.assertEqual(self.reconcile(), previous + 1)
        with closing(sqlite3.connect(self.f.db)) as db:
            for statement in [
                'UPDATE order_chart_drawings SET point=0 WHERE order_id=?',
                'DELETE FROM order_chart_drawings WHERE order_id=?',
                'UPDATE order_chart_origins SET price=price+1 WHERE order_id=?',
            ]:
                with self.assertRaises(sqlite3.IntegrityError):
                    db.execute(statement, (result['id'],))
                db.rollback()

    def test_invalid_anchor_never_reserves_funds(self):
        before = self.reconcile()
        for patch in [
            dict(tool='unknown'),
            dict(point=2),
            dict(point=-1),
            dict(point=True),
            dict(tool='horizontalStraightLine', point=1),
            dict(atMs=self.at - 1000),
            dict(atMs=self.at + 60000),
            dict(atMs=self.at + 1),
            dict(index=0),
        ]:
            value = {**self.origin, 'drawing': {**self.origin['drawing'], **patch}}
            self.f.cmd(self.buyer, 'order', chartPrice=value, want=422, **self.body)
        for change in [
            dict(field='cursor'),
            dict(drawing=None),
            dict(openTime=self.at + 1000),
            dict(price='2006'),
        ]:
            self.f.cmd(self.buyer, 'order', chartPrice={**self.origin, **change}, want=422, **self.body)
        self.assertEqual(self.wallet(self.buyer, 'spot'), 50)
        self.assertEqual(self.reconcile(), before)

    def test_isolated_mark_and_perpetual_leap_month_keep_the_anchor_after_cancellation(self):
        before = self.reconcile()
        self.credit(self.buyer, 60)
        self.move(self.buyer, 'margin:ETH', 30)
        self.move(self.buyer, 'futures', 30)
        for venue, wallet, symbol, price, quantity, source in [
            ('spot', 'margin', 'ETH', '1970', '0.005', 'venue-margin-mark'),
            ('spot', 'margin:ETH', 'ETH', '1970', '0.005', 'venue-margin-mark'),
            ('perp', 'futures', 'SOL', '100', '0.15', 'venue-perp'),
            ('perp', 'futures', 'SOL', '100', '0.15', 'venue-index'),
        ]:
            origin = dict(
                symbol=symbol + 'USDT',
                source=source,
                interval='1M',
                openTime=1706745600000,
                field='drawing',
                price=price,
                drawing=dict(tool='parallelStraightLine', point=2, atMs=1709251199000),
            )
            order = self.f.cmd(
                self.buyer,
                'order',
                venue=venue,
                wallet=wallet,
                symbol=symbol,
                side='buy',
                type='limit',
                price=price,
                quantity=quantity,
                leverage=3,
                chartPrice=origin,
            )
            self.assertEqual(order['chartPrice'], origin)
            self.f.cmd(self.buyer, 'cancel_order', id=order['id'])
            receipt = self.f.api('/orders/receipt?order=' + order['id'], self.buyer)['detail']
            self.assertEqual((receipt['state'], receipt['chartPrice']), ('cancelled', origin))
        self.assertEqual(self.reconcile(), before + 4)
