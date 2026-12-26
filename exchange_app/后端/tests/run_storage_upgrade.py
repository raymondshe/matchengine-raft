"""Exercise a live SQLite engine upgrade and authenticated backup restore on funded local orders."""
import argparse
import json
import subprocess
import uuid
from contextlib import ExitStack
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch

import fixture
from run_insurance_settlements import FundedExchange
from run_trade_commissions import publish, spot_traders


def command(executable, server, *args, db=None):
    env = {**server.env, 'EXCHANGE_DB': str(db or server.db)}
    result = subprocess.run([str(executable), *map(str, args)], env=env,
                            check=True, capture_output=True, text=True, timeout=60)
    return json.loads(result.stdout)


def main(previous):
    current = fixture.BIN.resolve()
    if previous == current or not previous.is_file():
        raise ValueError('请选择升级前的后端可执行文件')
    with ExitStack() as stack:
        with patch.object(fixture, 'BIN', previous):
            exchange = FundedExchange(stack)
            server, case = exchange.f, exchange.case
            buyer, _, _, seller, _ = spot_traders(exchange)
            publish(exchange, 'spot', 'ETH', 500, 1000)
            nonce = uuid.uuid4().hex
            sale = dict(venue='spot', symbol='ETH', type='limit', side='sell', price='2000', quantity='.2', nonce=nonce)
            submitted = server.cmd(seller, 'order', **sale)
            case.order(buyer, 'buy', '.1', 2000)
            path = '/orders/receipt?order=' + submitted['id']
            first_fills = server.api(path, seller)['items']
            assert len(first_fills) == 1 and case.wallet(seller, 'spot', 'ETH', 'held') == Decimal('.1')
            key = server.path / 'restore.agekey'
            recipient = command(previous, server, 'ledger-recovery-key', key)['recipient']
            authority = command(previous, server, 'ledger-backup-authority')['authority']
            before = server.path / 'old-checkpoint'
            command(previous, server, 'backup-ledger', recipient, before)
            server.stop()

        server.start()
        assert server.api(path, seller)['items'] == first_fills
        assert server.cmd(seller, 'order', **sale) == submitted
        assert case.wallet(seller, 'spot', 'ETH', 'held') == Decimal('.1')
        assert case.wallet(seller, 'spot', 'USDT') == Decimal('199.9')
        case.order(buyer, 'buy', '.1', 2000)
        fills = server.api(path, seller)['items']
        assert len(fills) == 2 and len({r['seq'] for r in fills}) == 2
        assert case.wallet(seller, 'spot', 'ETH', 'held') == 0
        assert case.wallet(seller, 'spot', 'USDT') == Decimal('399.8')
        assert case.wallet(buyer, 'spot', 'ETH') == Decimal('.1998')

        after = server.path / 'new-checkpoint'
        command(current, server, 'backup-ledger', recipient, after)
        for checkpoint, trade_count in ((before, 1), (after, 2)):
            target = server.path / (checkpoint.name + '-review')
            restored = command(current, server, 'restore-ledger', checkpoint, authority, key, target)
            assert (restored['state'], restored['mismatches']) == ('review', 0)
            report = command(current, server, 'audit-trade-fees', db=target / 'exchange.sqlite3')
            assert (report['entries'], report['mismatches']) == (trade_count * 2, 0)
        for name in ('audit-wallets', 'audit-trade-fees', 'audit-spot-settlements'):
            server.cli(name)
        print('Old and new signed backups restored. Resting funds, idempotent retries and two fills reconciled.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous_server', type=Path)
    main(parser.parse_args().previous_server.resolve())
