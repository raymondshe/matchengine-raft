"""Browser smoke test with real matched spot orders and a private isolated loan."""

import time

from run_dual_reference import browser
from test_spot_deadlines import SpotDeadlines, terms


def main():
    c = SpotDeadlines()
    try:
        c.setUpClass()
        c.setUp()
        f = c.f
        a, uid, account = c.user("deadline-client")
        c.traders.append(a)
        c.credit(a, 2000)
        c.move(a, "spot", 1000)
        c.move(a, "margin:ETH", 1000)
        b = c.spot()
        c.order(b, "sell", ".04", 1990)
        oid = c.trade(a, "sell", ".1", 2100, maxBorrow=".1", **terms())["id"]
        c.earlier([oid], (int(time.time()) + 1) * 1000)
        c.expired(a, oid)
        browser(f, account, flow="spot-gtd", uid=uid, order=oid)
        assert c.rows(
            "SELECT o.wallet,o.state,o.remaining,d.active FROM order_deadlines d JOIN orders o ON d.order_id=o.id WHERE d.owner=? ORDER BY o.seq",
            uid,
        ) == [
            ("margin:ETH", "expired", 10000000, 0),
            ("spot", "cancelled", 6000000, 0),
            ("spot", "cancelled", 6000000, 0),
            ("margin:ETH", "open", 5000000, 1),
        ]
        assert c.rows(
            "select free,held from wallets where uid=? and wallet='spot' and asset='USDT'",
            uid,
        ) == [(92040000000, 0)]
        assert c.rows(
            "select count(*) from support_cases where owner=? and kind='order' and reference=?",
            uid,
            oid,
        ) == [(1,)]
        c.check()
        f.cli("audit-support")
        print(
            "Verified customer orders, fills, timed isolated repayment, staff receipt and administrator."
        )
    finally:
        c.doClassCleanups()


if __name__ == "__main__":
    main()
