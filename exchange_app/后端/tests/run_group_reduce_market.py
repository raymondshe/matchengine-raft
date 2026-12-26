"""Public Bitget futures prices, local matching and disposable balances only."""

import os
import time
import uuid
from decimal import ROUND_CEILING
from decimal import Decimal as D
from unittest.mock import patch
from urllib.parse import urlsplit

from fixture import Instance
from run_grid_market import STEPS
from run_sandbox_perp import SOURCE
from test_group_reduce import ROOT, command
from test_platform import PlatformCase


def run():
    with (
        patch.dict(os.environ, EXCHANGE_SANDBOX_PERP_PROVIDER="bitget"),
        Instance(sandbox=True) as f,
    ):
        assert (
            urlsplit(f.base).hostname == "127.0.0.1"
            and f.api("/health")["mode"] == "c2c-sandbox"
        )
        f.stop()
        f.env.pop("INDEX_ORIGIN")
        started = int(time.time() * 1000)
        f.start()
        assert f.api("/health")["perpetualSource"] == SOURCE
        case = PlatformCase()
        case.sandbox = True
        case.f = f
        a, _, _ = case.user("group-bid")
        b, _, _ = case.user("group-ask")
        admin = f.api("/login", data=f.staff["平台管理员"])["token"]
        for t in a, b:
            f.cmd(t, "sandbox_fund")
            case.move(t, "futures", 500)
        f.cmd(a, "set_xlan_mode", mode="earn", expected="0")
        for sym in STEPS:

            def quote(sym=sym):
                return f.api("/market?venue=perp&symbol=" + sym).get("mark") or {}

            def ready():
                m = quote()
                return m.get("fresh") and m.get("atMs", 0) > started

            case.wait_for(ready, 45)
            mark = quote()
            assert mark["source"] == SOURCE
            price = D(mark["price"]).quantize(D(".01"))
            unit = (D(10) / price).quantize(D(".0001"), ROUND_CEILING) * 2
            for i in [1, 2]:
                case.order(a, "buy", unit * i, price, sym=sym, venue="perp", leverage=5)
                case.order(
                    b, "sell", unit * i, price, sym=sym, venue="perp", leverage=5
                )
            f.cmd(
                admin,
                "set_trade_fees",
                venue="perp",
                symbol=sym,
                makerPpm=200,
                takerPpm=500,
                expected="0",
            )
            # The real paired seller closes existing shorts. Both sides must
            # reconcile when the selected sizes split the original contracts.
            lots = [
                l
                for l in case.me(b)["contracts"]
                if l["state"] == "open" and l["symbol"] == sym
            ]
            assert len(lots) == 2
            for l in lots:
                case.order(
                    b,
                    "buy",
                    l["quantity"],
                    price,
                    sym=sym,
                    venue="perp",
                    intent="close",
                    contract=l["id"],
                )
            for pct, mode in [(50, "proportional"), (100, "newest")]:
                q = f.api(
                    ROOT + "/preview",
                    a,
                    dict(
                        symbol=sym,
                        direction="long",
                        allocation=mode,
                        percent=pct,
                        bandBps=300,
                    ),
                )
                assert D(q["terms"]["quantity"]) == unit * D("1.5")
                assert D(q["terms"]["total"]["average"]) == price
                posted = f.api("/command", a, command(q), uuid.uuid4().hex)
                assert posted["terms"] == q["terms"] and len(posted["orders"]) == 2
            assert all(case.wallet(t, "futures", field="held") == 0 for t in (a, b))
            print(sym, "perp", price, "reduced", unit * 3, flush=True)
        assert case.wallet(a, asset="XLAN") > 0
        report = f.api("/staff/ledger/audit", admin)
        assert (
            report["positionReductions"],
            report["reduceOrders"],
            report["mismatches"],
        ) == (8, 16, 0)
        for cmd in [
            "audit-wallets",
            "audit-trade-fees",
            "audit-order-limits",
            "audit-perp-closes",
            "audit-funding",
        ]:
            f.cli(cmd)
        print("4 live references, 8 batches, 16 close orders and both sides reconciled")


if __name__ == "__main__":
    run()
