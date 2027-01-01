"""Carry an open perpetual, its exits, an active maker order and a ticket across an upgrade."""
import argparse
import os
from pathlib import Path
from unittest.mock import patch
import time
import uuid


def run(previous, current):
    os.environ['EXCHANGE_TEST_SERVER'] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_ledger_recovery import command
    from test_reversals import Reversals, ROOT

    case = Reversals()
    try:
        with patch.object(fixture, 'BIN', previous):
            case.setUp()
            f = case.f
            origin = case.start()
            f.cmd(case.a, 'position_exit', symbol='SOL', contract=origin, workingType='mark',
                  sizeMode='all', stopLoss={'trigger': '98', 'execution': 'market'})
            maker = case.order_at(case.m, 'buy', 2)
            ticket = f.cmd(case.m, 'ticket', receipt={'type': 'order', 'id': maker},
                           body='请核对升级前的挂单')['id']
            thread = '/tickets/' + ticket + '/messages'
            original = f.api(thread, case.m)['caseReceipt']['initial']
            wallets = [case.me(t)['wallets'] for t in (case.a, case.b, case.m)]
            f.stop()

        assert case.sql("SELECT COUNT(*) FROM sqlite_schema WHERE name='position_reversals'") == [(0,)]
        for check in ['audit-wallets', 'audit-trade-fees']:
            assert command(f, check)['mismatches'] == 0
        f.start()
        assert f.api(ROOT, case.a)['items'] == []
        assert [case.me(t)['wallets'] for t in (case.a, case.b, case.m)] == wallets
        assert f.api(thread, case.m)['caseReceipt']['initial'] == original
        assert case.sql('SELECT state,remaining FROM orders WHERE id=?', (maker,)) == [('open', 200000000)]
        review = case.preview()
        assert review['terms']['stops'] == 1
        terms = review['terms']
        assert terms['expiresMs'] - terms['quotedMs'] == 45_000
        before = case.snapshot()
        time.sleep(max(0, terms['expiresMs'] / 1000 - time.time() + 0.05))
        assert '过期' in case.submit(review, want=422)['error']
        assert case.snapshot() == before
        review = case.preview()
        nonce = uuid.uuid4().hex
        trade = case.submit(review, nonce=nonce)
        assert case.sql("SELECT state FROM exit_plans WHERE uid=?", (case.uid,)) == [('expired',)]
        tid = f.cmd(case.a, 'ticket', receipt={'type': 'position_reverse', 'id': trade['id']},
                    body='请核对反手新仓')['id']
        case.audit(1)
        secured = keys(f)
        f.stop()
        handoff(f, *secured)
        assert case.submit(review, nonce=nonce) == trade
        for ref in (origin, trade['openOrder'], trade['closeOrder'], trade['lots'][0]['id']):
            assert f.api(ROOT + '?reference=' + ref, case.a)['items'][0]['id'] == trade['id']
        assert f.api(thread, case.m)['caseReceipt']['initial'] == original
        current_card = f.api('/tickets/' + tid + '/messages', case.a)['caseReceipt']['current']
        assert current_card['openOrder'] == trade['openOrder']
        case.lot = trade['lots'][0]['id']
        case.order_at(case.m, 'sell', 2)
        again = case.submit(case.preview(leverage=10))
        assert again['terms']['direction'] == 'long'
        case.audit(2)
        case.tearDown()
        print('Open position, exit, wallets, maker and original ticket preserved. Expiry, signed recovery, retry, both tickets and second reversal verified.')
    finally:
        case.doCleanups()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous', type=Path)
    parser.add_argument('current', type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
