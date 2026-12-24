"""Private-chain funding, rolling upgrade, support receipt and signed restore for a sized order."""

from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch
import sqlite3
import time
import sys
import uuid

import fixture
from run_convert import fund_customer
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def main(previous, drawing=False):
    with ExitStack() as stack:
        with patch.object(fixture, 'BIN', previous):
            e = FundedExchange(stack, capacity=8)
            f, c = e.f, e.case
            buyer, owner, _ = fund_customer(e)
            c.move(buyer, 'spot', 60)
            c.move(e.admin, 'spot', 1, 'ETH')
            c.order(e.admin, 'sell', '.003', '1999')
            c.order(e.admin, 'sell', '.004', '2000')
        with second_service(f) as current:
            terms = dict(venue='spot', wallet='spot', symbol='ETH', side='buy', type='limit', price='2000')
            q = current.api('/orders/balance-size', buyer, data={**terms, 'unit': 'base', 'percent': 37})
            assert (q['input'], q['limit'], q['used']) == ('0.0111', '22.2', '22.2')
            order = dict(
                **terms,
                orderKind='order',
                quantity=q['input'],
                feeRevision=q['feeRevision'],
                balanceLimit={'percent': 37, 'asset': 'USDT', 'amount': q['limit']},
            )
            if drawing:
                opened = int(time.time() // 60 - 1) * 60000
                order['chartPrice'] = dict(
                    symbol='ETHUSDT',
                    source='venue-spot',
                    interval='1m',
                    openTime=opened,
                    price='2000',
                    field='drawing',
                    drawing=dict(tool='priceChannelLine', point=2, atMs=opened + 42000),
                )
            nonce = uuid.uuid4().hex
            f.cmd(buyer, 'balance_order', nonce=nonce, want=422, **order)
            assert c.wallet(buyer, 'spot') == 60
            placed = current.cmd(buyer, 'balance_order', nonce=nonce, **order)
            assert current.cmd(buyer, 'balance_order', nonce=nonce, **order) == placed
            assert (placed['filled'], placed['remaining']) == ('0.007', '0.0041')
            rid = placed['id']
            if drawing:
                assert placed['chartPrice'] == order['chartPrice']
                assert (
                    current.api('/orders/receipt?order=' + rid, buyer)['detail']['chartPrice']
                    == order['chartPrice']
                )
            recovered = current.api(
                '/orders/requests/receipt', buyer, data={'kind': 'balance_order', **order}, nonce=nonce
            )
            assert recovered['status'] == 'posted' and recovered['item'] == placed
            f.cmd(buyer, 'cancel_order', id=rid)
            assert c.wallet(buyer, 'spot') == Decimal('46.003') and c.wallet(buyer, 'spot', 'ETH') == Decimal(
                '.007'
            )
            chart = current.api(
                '/klines?source=venue-spot&symbol=ETHUSDT&interval=1d&limit=2&details=true&activity=true'
            )
            candle_times = [row[0] for row in chart['rows']]
            activity = list(chart['activity'].values())
            assert sum(int(flow['trades']) for flow in activity) == 2
            assert sum(Decimal(row[5]) for row in chart['rows']) == Decimal('.007')
            assert sum(Decimal(flow['quoteVolume']) for flow in activity) == Decimal('13.997')
            for token, side in ((buyer, 'buy'), (e.admin, 'sell')):
                marks = current.api(
                    '/klines/mine',
                    token,
                    data=dict(
                        source='venue-spot',
                        symbol='ETHUSDT',
                        interval='1d',
                        account='spot',
                        times=candle_times,
                    ),
                )['markers']
                assert all(set(mark) == {'time', side} and mark['time'] in candle_times for mark in marks)
                assert sum(int(mark[side]['trades']) for mark in marks) == 2
                assert sum(Decimal(mark[side]['quoteVolume']) for mark in marks) == Decimal('13.997')
            case = current.cmd(
                buyer, 'ticket', receipt={'type': 'order', 'id': rid}, body='核对原始比例与成交金额'
            )['id']
            agent = current.api('/login', data=f.staff['客服坐席'])['token']
            current.cmd(agent, 'claim_ticket', id=case)
            messages = '/tickets/' + case + '/messages'
            for token in (buyer, agent, e.admin):
                case_data = current.api(messages, token)['caseReceipt']
                if drawing:
                    assert (
                        case_data['initial']['drawingOrigin']
                        == case_data['current']['drawingOrigin']
                        == order['chartPrice']
                    )
                assert (
                    case_data['initial']['balanceSizing']
                    == case_data['current']['balanceSizing']
                    == placed['balanceSizing']
                )
            report = current.api('/orders/limits/audit', e.admin)
            if drawing:
                assert (report['drawingOrders'], report['drawingDifferences']) == (1, 0)
            assert (report['balanceOrders'], report['balanceDifferences'], report['mismatches']) == (1, 0, 0)
            assert command(f, 'audit-wallets')['mismatches'] == 0
            current.cli('audit-support')
            key, archive, target = (f.path / n for n in ('balance.agekey', 'archive', 'review'))
            recipient = command(f, 'ledger-recovery-key', key)['recipient']
            pin = command(f, 'ledger-backup-authority')['authority']
            command(f, 'backup-ledger', recipient, archive)
            restored = command(f, 'restore-ledger', archive, pin, key, target)
            assert restored['state'] == 'review' and restored['mismatches'] == 0
            with (
                closing(sqlite3.connect(f.db)) as source,
                closing(sqlite3.connect(target / 'exchange.sqlite3')) as review,
            ):
                for table in (
                    'order_balance_sizes',
                    'wallets',
                    'orders',
                    'commands',
                    'fills',
                    'movements',
                    'support_cases',
                    *(('order_chart_origins', 'order_chart_drawings') if drawing else ()),
                ):
                    # Session/control reads during a normal backup never change these records.
                    query = 'SELECT * FROM ' + table
                    assert sorted(source.execute(query)) == sorted(review.execute(query)), table
                assert review.execute(
                    "SELECT count(*) FROM sqlite_schema WHERE tbl_name='order_balance_sizes' AND name GLOB 'ledger_write_guard_*'"
                ).fetchone() == (3,)
                if drawing:
                    assert review.execute(
                        "SELECT count(*) FROM sqlite_schema WHERE tbl_name='order_chart_drawings' AND name GLOB 'ledger_write_guard_*'"
                    ).fetchone() == (3,)
            c.tearDown()
            print(
                'Verified private funds, old and new writers, idempotent orders, support, audit and encrypted recovery.'
            )


if __name__ == '__main__':
    if len(sys.argv) not in (2, 3) or sys.argv[2:] not in ([], ['--drawing']):
        raise SystemExit('Pass the previous exchange-server executable, optionally followed by --drawing.')
    main(Path(sys.argv[1]).resolve(strict=True), drawing=sys.argv[2:] == ['--drawing'])
