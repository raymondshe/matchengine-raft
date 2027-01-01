"""Public spot and Bitget futures reference prices, local matching and disposable balances only."""

import os
import time
from decimal import ROUND_CEILING
from decimal import Decimal as D
from unittest.mock import patch
from urllib.parse import urlsplit

from fixture import Instance
from run_grid_market import STEPS
from run_sandbox_perp import SOURCE
from test_platform import PlatformCase
from test_scaled import ROOT, confirm, nonce, spec


def run():
    with patch.dict(os.environ, EXCHANGE_SANDBOX_PERP_PROVIDER="bitget"), Instance(sandbox=True) as f:
        assert urlsplit(f.base).hostname == "127.0.0.1" and f.api("/health")["mode"] == "c2c-sandbox"
        f.stop()
        f.env.pop("INDEX_ORIGIN")
        started = int(time.time() * 1000)
        f.start()
        assert f.api("/health")["perpetualSource"] == SOURCE
        case = PlatformCase()
        case.sandbox = True
        case.f = f
        a, _, _ = case.user("scaled-bids")
        b, _, _ = case.user("scaled-asks")
        admin = f.api("/login", data=f.staff["平台管理员"])["token"]
        for t in a, b:
            f.cmd(t, "sandbox_fund")
            f.cmd(t, "sandbox_trade_assets")
            for w in ["spot", "futures"]:
                case.move(t, w, 400)
        for sym, step in STEPS.items():
            for venue in ("spot", "perp"):
                perp = venue == "perp"

                def quote(venue=venue, sym=sym):
                    return f.api("/market?venue=" + venue + "&symbol=" + sym).get("mark") or {}

                def ready():
                    m = quote()
                    return m.get("fresh") and m.get("atMs", 0) > started

                case.wait_for(ready, 45)
                m = quote()
                if perp:
                    assert m["source"] == SOURCE
                mark = D(m["price"])
                price = mark.quantize(D(".01"))
                lo = (mark * D(".99")).quantize(D(".01"))
                hi = (mark * D("1.01")).quantize(D(".01"))
                unit = (D(11) / mark).quantize(D(".0001" if perp else step), ROUND_CEILING)
                qty = 3 * unit
                if not perp:
                    case.move(b, "spot", qty, sym)
                f.cmd(
                    admin, "set_trade_fees", venue=venue, symbol=sym, makerPpm=200, takerPpm=500, expected="0"
                )
                fields = {"market": "futures", "leverage": 5} if perp else {}
                body = spec(
                    symbol=sym, lower=str(lo), upper=str(hi), quantity=str(qty), postOnly=True, **fields
                )
                q = f.api(ROOT + "/preview", a, body)
                i = f.api("/command", a, confirm(q), nonce())["id"]

                def view(i=i):
                    return f.api(ROOT + "/detail?id=" + i, a)

                assert view()["batch"]["open"] == 3
                order = {"venue": venue, "sym": sym}
                if perp:
                    order.update(leverage=5)
                assert D(case.order(b, "sell", qty, lo, **order)["filled"]) == qty
                d = view()
                assert d["batch"]["state"] == "filled" and d["batch"]["execution"]["held"] == "0"
                assert all(
                    D(r["filled"]) == unit and r["price"] == r["average"] and D(r["commission"]["paid"]) > 0
                    for r in d["items"]
                )
                if perp:
                    lots = [r for r in case.me(a)["contracts"] if r["state"] == "open"]
                    assert len(lots) == 3
                    for lot in lots:
                        order.update(intent="close", contract=lot["id"])
                        case.order(a, "sell", unit, price, **order)
                        assert D(case.order(b, "buy", unit, price, **order)["filled"]) == unit
                    assert all(case.wallet(t, "futures", field="held") == 0 for t in [a, b])
                else:
                    assert case.wallet(a, "spot", field="held") == case.wallet(b, "spot", sym, "held") == 0
                    assert case.wallet(a, "spot", sym) == qty - sum(
                        D(r["commission"]["paid"]) for r in d["items"]
                    )
                print(
                    sym, venue, mark, "traded", qty, "average", d["batch"]["execution"]["average"], flush=True
                )
        audit = f.api("/staff/ledger/audit", admin)
        assert (audit["scaledBatches"], audit["scaledOrders"], audit["mismatches"]) == (8, 24, 0)
        for cmd in [
            "audit-wallets",
            "audit-spot-settlements",
            "audit-trade-fees",
            "audit-order-limits",
            "audit-perp-closes",
        ]:
            f.cli(cmd)


if __name__ == "__main__":
    run()
