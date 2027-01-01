"""Public spot references. Orders, margin, points and matching stay on a disposable loopback service."""

import time
from decimal import ROUND_CEILING
from decimal import Decimal as D
from urllib.parse import urlsplit

from fixture import Instance
from run_grid_market import STEPS
from test_platform import PlatformCase


def run():
    with Instance(sandbox=True) as f:
        assert (
            urlsplit(f.base).hostname == "127.0.0.1"
            and f.api("/health")["mode"] == "c2c-sandbox"
        )
        f.stop()
        f.env.pop("INDEX_ORIGIN")
        start = int(time.time() * 1000)
        f.start()
        case = PlatformCase()
        case.f = f
        buyer, _, _ = case.user("ice-public-buy")
        seller, _, _ = case.user("ice-public-sell")
        admin = f.api("/login", data=f.staff["平台管理员"])["token"]
        for u in [buyer, seller]:
            f.cmd(u, "sandbox_fund")
            f.cmd(u, "sandbox_trade_assets")
            f.cmd(u, "set_xlan_mode", expected="0", mode="earn")
        for sym, step in STEPS.items():

            def mark(sym=sym):
                return f.api("/market?venue=spot&symbol=" + sym).get("mark") or {}

            def ready():
                m = mark()
                return m.get("fresh") and m.get("atMs", 0) > start

            case.wait_for(ready, 45)
            price = D(mark()["price"]).quantize(D(".01"))
            unit = (D(3) / price).quantize(D(step), ROUND_CEILING)
            qty = 12 * unit
            wallet = "margin:" + sym
            case.move(buyer, wallet, 100)
            case.move(seller, "spot", qty, sym)
            f.cmd(
                admin,
                "set_trade_fees",
                venue="spot",
                symbol=sym,
                makerPpm=500,
                takerPpm=1000,
                expected="0",
            )
            args = {
                "symbol": sym,
                "venue": "spot",
                "quantity": str(qty),
                "price": str(price),
            }
            ask = f.cmd(
                seller,
                "iceberg_order",
                type="limit_maker",
                side="sell",
                icebergQty=str(4 * unit),
                wallet="spot",
                **args,
            )
            url = "/depth?source=venue-spot&symbol=" + sym + "USDT"
            assert D(f.api(url)["asks"][0][1]) == 4 * unit
            bid = f.cmd(
                buyer,
                "iceberg_order",
                type="limit",
                timeInForce="GTC",
                side="buy",
                icebergQty=str(3 * unit),
                wallet=wallet,
                **args,
            )
            assert bid["state"] == "filled" and D(bid["filled"]) == qty
            assert not f.api(url)["asks"]
            receipts = []
            for u, r, n in [(buyer, bid, 4), (seller, ask, 3)]:
                result = f.api("/orders/receipt?order=" + r["id"], u)
                d = result["detail"]
                assert (
                    d["state"] == "filled"
                    and d["reserve"] == "0"
                    and d["iceberg"]["part"] == n
                )
                assert len(d["iceberg"]["refills"]) == n - 1
                assert len(result["items"]) == 6
                assert sum(D(t["quantity"]) for t in result["items"]) == qty
                receipts.append(
                    sum(D(t["commission"]["paid"]) for t in result["items"])
                )
            assert case.wallet(buyer, wallet, sym) == qty - receipts[0]
            assert case.wallet(buyer, wallet) == 100 - price * qty
            assert case.wallet(seller, "spot", sym) == 0
            print(
                sym,
                "spot maker and isolated buyer at",
                price,
                "qty",
                qty,
                "refills 2+3, 6 fills, fees",
                receipts,
                flush=True,
            )
        totals = f.api("/staff/ledger/audit", admin)
        assert (
            totals["icebergOrders"],
            totals["icebergRefills"],
            totals["mismatches"],
        ) == (8, 20, 0)
        for cli in [
            "audit-wallets",
            "audit-trade-fees",
            "audit-isolated-margin",
            "audit-order-limits",
        ]:
            f.cli(cli)
        points = [case.wallet(t, "funding", "XLAN") for t in (buyer, seller)]
        assert min(points) > 0
        print("Eight full receipts, 24 fills, XLAN", points, "audits passed")


if __name__ == "__main__":
    run()
