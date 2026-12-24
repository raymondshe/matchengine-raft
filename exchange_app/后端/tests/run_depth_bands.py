"""Check a rolling upgrade against funded orders and a signed, read-only restore."""
from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
import sqlite3
import sys
from unittest.mock import patch

import fixture
from run_convert import fund_customer
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_chart_stream import ChartSocket
from test_ledger_recovery import command


def main(previous):
    with ExitStack() as stack:
        with patch.object(fixture, 'BIN', previous):
            e = FundedExchange(stack, capacity=8)
            f, c = e.f, e.case
            buyer, _, _ = fund_customer(e)
            c.move(buyer, 'spot', 60)
            c.move(e.admin, 'spot', 1, 'ETH')
            c.order(e.admin, 'sell', '.01', '2000.01')
            second = c.order(e.admin, 'sell', '.03', '2000.02')
        group = '/depth?source=venue-spot&symbol=ETHUSDT&step=10'
        with second_service(f) as upgraded:
            with closing(ChartSocket(upgraded.base, path='/api'+group.replace('/depth?', '/depth/stream?'))) as ws:
                initial = ws.next('snapshot')
                assert initial['asks'] == [['2010', '0.04']]
                assert initial['bands']['asks'] == [
                    {'first':'2000.01','last':'2000.02','count':2,'quote':'80.0007'}]
                # The process running the previous release still commits all its depth changes atomically.
                assert c.order(buyer, 'buy', '.012', '2000.02')['filled'] == '0.012'
                partial = ws.next('snapshot')
                assert partial['asks'] == [['2010', '0.028']]
                assert partial['bands']['asks'][0]['quote'] == '56.00056'
                f.cmd(e.admin, 'cancel_order', id=second['id'])
                assert ws.next('snapshot')['asks'] == []
                upgraded.cmd(e.admin, 'order', venue='spot', symbol='ETH', side='sell',
                             type='limit', quantity='0.05', price='2000.03')
                final = ws.next('snapshot')
                assert final['asks'] == [['2010', '0.05']]
                old = f.api('/depth?source=venue-spot&symbol=ETHUSDT')
                assert old['asks'] == [['2000.03', '0.05']] and old['revision'] == final['revision']
            assert c.wallet(buyer, 'spot') == Decimal('35.99986')
            assert c.wallet(buyer, 'spot', 'ETH') == Decimal('.012')
            assert command(f, 'audit-wallets')['mismatches'] == 0
            key, archive, target = (f.path / name for name in ('depth.agekey', 'archive', 'review'))
            recipient = command(f, 'ledger-recovery-key', key)['recipient']
            pin = command(f, 'ledger-backup-authority')['authority']
            command(f, 'backup-ledger', recipient, archive)
            restored = command(f, 'restore-ledger', archive, pin, key, target)
            assert restored['state'] == 'review' and restored['mismatches'] == 0
            with closing(sqlite3.connect(f.db)) as live, closing(sqlite3.connect(target / 'exchange.sqlite3')) as review:
                for table in ('depth_books','depth_levels','depth_level_changes','orders','fills','wallets','movements'):
                    query = 'SELECT * FROM ' + table
                    assert sorted(live.execute(query)) == sorted(review.execute(query)), table
                assert review.execute('SELECT count(*) FROM depth_level_changes').fetchone()[0] > 0
                guards = review.execute("SELECT count(*) FROM sqlite_schema WHERE tbl_name='depth_level_changes' AND name GLOB 'ledger_write_guard_*'")
                assert guards.fetchone() == (3,)
            c.tearDown()
            print('Previous and current writers, complete price groups, actual fills and encrypted recovery agree.')


if __name__ == '__main__':
    if len(sys.argv) != 2:
        raise SystemExit('Pass the previous exchange-server executable as the only argument.')
    main(Path(sys.argv[1]).resolve(strict=True))
