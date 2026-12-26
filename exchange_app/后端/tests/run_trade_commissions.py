"""Verify trading commissions against deposits on an isolated EVM node and actual Rust fills."""
from contextlib import ExitStack, closing
from decimal import Decimal
import json
import sqlite3

from run_insurance_settlements import FundedExchange


def publish(e, venue, symbol, maker, taker):
    policy = e.f.api(f'/market?venue={venue}&symbol={symbol}')['rules']['feeSchedule']
    return e.f.cmd(e.admin, 'set_trade_fees', venue=venue, symbol=symbol, expected=policy['revision'],
                   makerPpm=maker, takerPpm=taker)['revision']


def spot_traders(e):
    buyer, buyer_id, credentials = e.case.user('receipt-buyer')
    seller, seller_id, _ = e.case.user('receipt-seller')
    e.deposit(buyer, 1000)
    e.case.move(buyer, 'spot', 1000)
    address = e.address()
    assert e.f.cmd(seller, 'address', network='ERC20')['address'].lower() == address
    before = int(e.node.call('eth_getBalance', address, 'latest'), 16)
    tx = e.node.send_asset('ETH', address, 1)
    e.node.finalize()
    assert int(e.node.call('eth_getTransactionReceipt', tx)['status'], 16) == 1
    assert int(e.node.call('eth_getBalance', address, 'latest'), 16) - before == 10**18
    assert e.f.verify(seller, 'ERC20', tx)['new'] == 1
    e.case.move(seller, 'spot', 1, 'ETH')
    return buyer, buyer_id, credentials, seller, seller_id


def verify_spot(e, buyer_id, seller_id):
    with closing(sqlite3.connect(e.f.db)) as db:
        balances = {(uid, asset): (cash, held) for uid, asset, cash, held in db.execute(
            "SELECT uid,asset,free,held FROM wallets WHERE wallet='spot' AND uid IN (?,?)", (buyer_id, seller_id))}
        assert balances == {(buyer_id, 'ETH'): (9990000, 0), (buyer_id, 'USDT'): (800*10**8, 0),
                            (seller_id, 'ETH'): (90000000, 0), (seller_id, 'USDT'): (19990000000, 0)}, balances
        fees = db.execute("SELECT x.paid,x.waived,o.side FROM trade_fill_fees x JOIN orders o ON o.id=x.order_id "
                          "WHERE x.venue='spot' ORDER BY o.side").fetchall()
        assert fees == [(10000, 0, 'buy'), (10000000, 0, 'sell')], fees


def main():
    with ExitStack() as stack:
        e = FundedExchange(stack)
        buyer, bid, _, seller, sid = spot_traders(e)
        publish(e, 'spot', 'ETH', 500, 1000)
        e.case.order(seller, 'sell', '.1', 2000)
        result = e.case.order(buyer, 'buy', '.1', 2000)
        assert e.f.api('/orders/receipt?order='+result['id'], buyer)['items'][0]['commission']['paid'] == '0.0001'
        verify_spot(e, bid, sid)
        publish(e, 'perp', 'SOL', 200, 500)
        e.deposit(e.admin, 5)
        e.f.cmd(e.admin, 'fund_insurance', symbol='SOL', quantity='5')
        e.seed()
        e.mark(114)
        with closing(sqlite3.connect(e.f.db)) as db:
            rows = db.execute("SELECT CASE WHEN a.seq IS NOT NULL THEN 'adl' ELSE l.route END,l.fill_seq "
                              "FROM perp_liquidations l LEFT JOIN perp_adl_executions a ON a.seq=l.seq ORDER BY l.seq").fetchall()
            assert [route for route, _ in rows] == ['book','book','paired','adl'], rows
            for route, seq in rows:
                if route == 'book':
                    sides = db.execute("SELECT o.side,o.intent,f.taker_side FROM trade_fill_fees x JOIN orders o ON o.id=x.order_id "
                                       "JOIN fills f ON f.seq=x.fill_seq WHERE x.fill_seq=?", (seq,)).fetchall()
                    assert sides == [('sell', 'open', 'buy')], sides
                else:
                    assert seq is None
        # Restore the admin session after a service restart using its original credential and device.
        e.f.stop()
        e.f.start()
        e.admin = e.f.api('/login', data=e.f.staff['平台管理员'])['token']
        audit = e.f.api('/fees/audit', e.admin)
        assert (audit['entries'], audit['mismatches']) == (6, 0), audit
        total = {r['asset']: Decimal(r['amount']) for r in e.f.api('/fees/admin?venue=spot&symbol=ETH', e.admin)['balances']}
        assert total == {'ETH': Decimal('.0001'), 'USDT': Decimal('.2625')}, total
        verify_spot(e, bid, sid)
        e.f.cli('audit-trade-fees')
        e.f.cli('audit-insurance')
        e.case.tearDown()
        print(json.dumps({'confirmedETH': 1, 'confirmedUSDT': 10005, 'accountFeeRecords': audit['entries'],
                          'feeTreasuryETH': str(total['ETH']), 'feeTreasuryUSDT': str(total['USDT']), 'mismatches': 0}))


if __name__ == '__main__':
    main()
