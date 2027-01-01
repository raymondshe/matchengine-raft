"""Measure order-list and reconciliation queries against real orders on one funded account."""

from argparse import ArgumentParser
from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
import sqlite3
from statistics import median
from time import perf_counter

from run_convert import fund_customer
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def compare(db, file, historical_id, list_page=False):
    query = file.read_text()
    if list_page:
        query += ' LIMIT 100'
    earlier = query.replace('=+' + historical_id, '=' + historical_id)
    assert earlier != query

    def measure(statement):
        start = perf_counter()
        result = db.execute(statement).fetchall()
        return result, round((perf_counter() - start) * 1000, 2)

    expected, _ = measure(earlier)
    current, _ = measure(query)
    normalize = list if list_page else sorted
    assert normalize(current) == normalize(expected)
    before, after = [], []
    for _ in range(3):
        before.append(measure(earlier)[1])
        after.append(measure(query)[1])
    print(file.name, len(current), 'rows, previous', median(before), 'ms, indexed', median(after), 'ms')


def main(count):
    with ExitStack() as stack:
        exchange = FundedExchange(stack, capacity=8)
        server, accounts = exchange.f, exchange.case
        buyer, _, _ = fund_customer(exchange)
        accounts.move(buyer, 'spot', 60)
        accounts.move(exchange.admin, 'spot', '.003', 'ETH')
        accounts.order(exchange.admin, 'sell', '.003', 2000)
        assert accounts.order(buyer, 'buy', '.003', 2000)['filled'] == '0.003'
        terms = dict(venue='spot', wallet='spot', symbol='ETH', side='buy', type='limit', price='1970')
        q = server.api('/orders/balance-size', buyer, data={**terms, 'unit': 'base', 'percent': 50})
        stamp = server.api('/klines?source=venue-spot&symbol=ETHUSDT&interval=1m&limit=1&details=true')[
            'rows'
        ][0][0]
        origin = dict(
            symbol='ETHUSDT',
            source='venue-spot',
            interval='1m',
            openTime=stamp,
            price='1970',
            field='drawing',
            drawing=dict(tool='horizontalStraightLine', point=0, atMs=stamp),
        )
        ticket = dict(
            **terms,
            orderKind='order',
            quantity=q['input'],
            feeRevision=q['feeRevision'],
            chartPrice=origin,
            balanceLimit=dict(asset='USDT', amount=q['limit'], percent=50),
        )
        with second_service(server) as peer:
            for i in range(count):
                writer, other = (server, peer) if i % 2 == 0 else (peer, server)
                order = writer.cmd(buyer, 'balance_order', **ticket)
                assert order['state'] == 'open' and order['chartPrice'] == origin
                other.cmd(buyer, 'cancel_order', id=order['id'])
        page = server.api('/staff/orders', exchange.admin)
        assert len(page) == min(100, count + 2)
        assert all(r['drawingOrigin'] == origin for r in page[: min(100, count)])
        assert accounts.wallet(buyer, 'spot') == Decimal(54)
        assert accounts.wallet(buyer, 'spot', 'ETH') == Decimal('.003')
        assert accounts.wallet(buyer, 'spot', field='held') == 0
        audit = command(server, 'audit-order-limits')
        assert (audit['drawingOrders'], audit['balanceOrders'], audit['mismatches']) == (count, count, 0)
        assert command(server, 'audit-wallets')['mismatches'] == 0
        source = Path(__file__).resolve().parents[1] / 'src'
        with closing(sqlite3.connect(server.db.as_uri() + '?mode=ro', uri=True)) as db:
            compare(db, source / 'order_records/staff_orders.sql', 'o.id', True)
            compare(db, source / 'order_records/drawing_receipts.sql', 'd.order_id')
            compare(db, source / 'trade/balance_size/receipts.sql', 's.order_id')
        accounts.tearDown()


if __name__ == '__main__':
    parser = ArgumentParser()
    parser.add_argument('--orders', type=int, default=1000)
    args = parser.parse_args()
    if args.orders < 1:
        parser.error('orders must be positive')
    main(args.orders)
