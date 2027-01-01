"""Exercise simultaneous bond maturities, a late dispute and unrelated fills on an isolated service."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal

from load_market import stats
from load_merchant_exit import Sandbox


def main():
    merchants, hold_seconds, trader_count, rounds = 32, 6, 8, 12
    case = Sandbox()
    case.setUp()
    try:
        f = case.f
        f.stop()
        f.env['EXCHANGE_C2C_BOND_HOLD_SECONDS'] = str(hold_seconds)
        f.start()

        def shop(index):
            token, owner = case.merchant('maturity-shop-' + str(index))
            return token, owner, case.ad(token, '7.13', stock='20')

        with ThreadPoolExecutor(4) as pool:
            shops = list(pool.map(shop, range(merchants)))
        seller, contested_owner, listing = shops[0]
        buyer = case.user('maturity-buyer')[0]
        f.cmd(buyer, 'sandbox_fund')
        order = f.cmd(buyer, 'p2p_order', ad=listing, channel='bank', quantity='10')['id']
        f.cmd(buyer, 'p2p_step', id=order, step='cancel')

        def futures_account(index):
            trader = case.user('maturity-trader-' + str(index))[0]
            f.cmd(trader, 'sandbox_fund')
            case.move(trader, 'futures', 600 if index == trader_count else 100)
            return trader

        with ThreadPoolExecutor(4) as pool:
            traders = list(pool.map(futures_account, range(trader_count + 1)))
        ask = case.order(traders.pop(), 'sell', Decimal('.05') * trader_count * rounds,
                         '100', sym='SOL', venue='perp', leverage=5)

        def leave(shop):
            receipt = f.cmd(shop[0], 'merchant_exit', defer=True, expectedBond='100',
                            expectedHoldSeconds=hold_seconds, previousExit='', reason='商家退回履约保证金')
            assert (receipt['owner'], receipt['hold'], receipt['inventoryReleased']) == (shop[1], 'window', '20')
            return receipt

        with ThreadPoolExecutor(16) as pool:
            receipts = list(pool.map(leave, shops))
        first_due = min(r['earliestRefundMs'] for r in receipts)
        assert len({r['reference'] for r in receipts}) == merchants
        issue = f.cmd(buyer, 'c2c_after_sale', id=order, issue='paid_after_cancel', reason='核对历史订单付款')
        f.stop()
        f.start()
        assert time.time_ns() // 1_000_000 < first_due

        def trade(index):
            spans = []
            for trade_number in range(rounds):
                scheduled = first_due / 1000 + .09 * trade_number + .01 * index
                time.sleep(max(0, scheduled - time.time()))
                start = time.perf_counter()
                fill = case.order(traders[index], 'buy', '.05', '100', sym='SOL', venue='perp', leverage=5)
                assert fill['filled'] == '0.05'
                spans.append((time.time_ns() // 1_000_000, (time.perf_counter() - start) * 1000))
            return spans

        with ThreadPoolExecutor(trader_count) as pool:
            fills = [span for stream in pool.map(trade, range(trader_count)) for span in stream]
        with closing(sqlite3.connect(f.db)) as db:
            def completed():
                return db.execute("SELECT COUNT(*) FROM c2c_merchant_exits WHERE state='done'").fetchone()[0]
            case.wait_for(lambda: completed() == merchants - 1, 20)
            due = db.execute("SELECT earliest_ms,finished_ms FROM c2c_merchant_exits WHERE state='done'").fetchall()
            assert db.execute("SELECT owner,hold,returned FROM c2c_merchant_exits WHERE state='held'").fetchall() == [(contested_owner, 'after_sale', None)]
            assert db.execute('SELECT COUNT(*) FROM fills WHERE sell=?', (ask['id'],)).fetchone()[0] == len(fills)
        assert case.wallet(seller, 'merchant_bond', field='held') == 100
        assert min(finish - deadline for deadline, finish in due) >= 0
        first_finished = min(finish for _, finish in due)
        last_finished = max(finish for _, finish in due)
        overlapping = sum(first_finished <= end <= last_finished for end, _ in fills)
        assert any(first_due <= end <= last_finished for end, _ in fills)

        f.cmd(case.support, 'claim_ticket', id=issue['ticket'])
        claim = f.cmd(case.support, 'bond_propose', order=order, review=issue['review'],
                      disposition='bond_only', quantity='7', reason='客服核对订单收款')['id']
        f.cmd(case.admin, 'bond_review', id=claim, decision='approved', reason='管理员独立复核')
        case.wait_for(lambda: case.wallet(seller, 'merchant_bond', field='held') == 0)
        with closing(sqlite3.connect(f.db)) as db:
            unit = 10**8
            rows = db.execute("""SELECT x.owner,x.returned,w.free,w.held FROM c2c_merchant_exits x
                JOIN wallets w ON w.uid=x.owner AND w.wallet='funding' AND w.asset='USDT' WHERE x.state='done'""").fetchall()
            assert len(rows) == merchants and all(
                (returned, free, held) == ((93 if owner == contested_owner else 100)*unit,
                                          (993 if owner == contested_owner else 1000)*unit, 0)
                for owner, returned, free, held in rows)
            assert db.execute('SELECT COUNT(*) FROM movements m JOIN c2c_merchant_exits x ON m.ref=x.id').fetchone()[0] == 2*merchants
            assert not db.execute('PRAGMA foreign_key_check').fetchone()
        assert case.wallet(buyer) == 1007
        assert case.audit()['summary']['mismatches'] == 0
        case.tearDown()
        print(json.dumps(dict(merchants=merchants, refund_usdt=100*merchants-7, compensation_usdt=7,
              maturity_lag=stats([finish-deadline for deadline, finish in due]), fills=len(fills),
              fills_between_first_and_last_refund=overlapping, order_latency=stats([length for _, length in fills]),
              differences=0)))
    finally:
        case.doCleanups()


if __name__ == '__main__':
    main()
