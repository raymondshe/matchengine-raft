"""Wait past a real server cutoff. Never rewrite a ledger timestamp."""

import time
from decimal import Decimal as D

from test_c2c_incoming import second_service
from test_spot_deadlines import SpotDeadlines, terms


def main():
    t = SpotDeadlines()
    try:
        t.setUpClass()
        t.setUp()
        f = t.f
        a, b = t.spot(), t.spot()
        m, _ = t.trader(1000)
        server = f.api("/market?venue=spot&symbol=ETH")["serverTime"]
        end = (server // 1000 + 616) * 1000
        buy = t.order(a, "buy", ".15", 1980, **terms(end + 674))
        t.order(b, "sell", ".05", 1980)
        sale = t.trade(m, "sell", ".1", 2100, maxBorrow=".1", **terms(end + 283))
        t.assertEqual(buy["goodTillDate"], end)
        t.assertEqual(sale["goodTillDate"], end)
        print("Live HTTP terms accepted, normalized cutoff", end, flush=True)

        def wait(ms):
            while (remaining := (ms / 1000 - time.time())) > 0:
                time.sleep(min(remaining, 20))

        wait(end - 580000)
        replacement = t.edit(a, t.current(a, buy["id"]), ".08", 1975)
        t.assertEqual(replacement["goodTillDate"], end)
        t.assertEqual(replacement["method"], "replace")
        t.assertEqual(t.report(a, buy["id"])["detail"]["state"], "cancelled")
        f.stop()
        f.start()
        print("Replaced inside final ten minutes and restarted", flush=True)
        wait(end - 12000)
        with second_service(f):
            wait(end - 2500)
            t.assertEqual(t.wallet(a, "spot", "USDT", "held"), D(158))
            t.assertEqual(t.wallet(m, "margin:ETH", "ETH", "held"), D(".1"))
            print("Both holds still present immediately before cutoff", flush=True)
            wait(end)
            x = t.expired(a, replacement["id"])
            y = t.expired(m, sale["id"])
            for e in (x, y):
                t.assertGreaterEqual(e["atMs"], end)
            t.assertEqual(
                (x["released"], x["asset"], x["repaid"]), ("158", "USDT", "0")
            )
            t.assertEqual(
                (y["released"], y["asset"], y["repaid"]), ("0.1", "ETH", "0.1")
            )
            t.assertEqual(t.wallet(a, "spot"), 2401)
            t.assertEqual(t.wallet(m, "margin:ETH", "ETH"), 0)
            print("Release lag in milliseconds", x["atMs"] - end, y["atMs"] - end)
        t.check()
        t.tearDown()
        print(
            "Verified timed release, repayment, replacement, restart and concurrent workers."
        )
    finally:
        t.doClassCleanups()


if __name__ == "__main__":
    main()
