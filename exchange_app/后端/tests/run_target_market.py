"""Public reference prices, private accounts and a local order book. No third-party orders."""

import os
import time
from decimal import ROUND_CEILING
from decimal import Decimal as D
from unittest.mock import patch
from urllib.parse import urlsplit

from run_sandbox_perp import SOURCE
from test_pnl_targets import Targets


def run():
    c = Targets()
    with patch.dict(os.environ, EXCHANGE_SANDBOX_PERP_PROVIDER="bitget"):
        try:
            c.setUp()
            f = c.f
            assert (
                urlsplit(f.base).hostname == "127.0.0.1"
                and f.api("/health")["mode"] == "c2c-sandbox"
            )
            f.stop()
            f.env.pop("INDEX_ORIGIN")
            started = int(time.time() * 1000)
            f.start()
            assert f.api("/health")["perpetualSource"] == SOURCE
            other, _, _ = c.account("price-match")
            lots = {}
            for sym in ("ETH", "SOL", "BTC", "BNB"):
                route = "/market?venue=perp&symbol=" + sym

                def ready(url=route):
                    m = f.api(url).get("mark") or {}
                    return (
                        m.get("fresh") and m["atMs"] > started and m["source"] == SOURCE
                    )

                c.wait_for(ready, 45)
                market = f.api(route)
                mark = D(market["mark"]["price"]).quantize(D(".01"))
                q = (D(36) / mark).quantize(
                    D(market["rules"]["quantityStep"]), ROUND_CEILING
                )
                lot = c.lot("buy", sym, q, mark)
                lots[sym] = (q, mark, lot)
                assert (
                    c.limit(c.peer, sym, "buy", q, mark, intent="close", contract=lot)[
                        "state"
                    ]
                    == "open"
                )
            status = c.read()["status"]
            assert (
                status["contract"]["total"] == "0" and len(status["mark"]["items"]) == 4
            )
            key = c.arm(source="contract", profit="0.5", loss=None)
            qty, entry, _ = lots["ETH"]
            level = (entry * D("1.025")).quantize(D(".01"))
            assert c.limit(c.maker, "ETH", "sell", qty, level)["state"] == "open"
            assert c.limit(other, "ETH", "buy", qty, level)["state"] == "filled"
            r, record = c.result(key)
            assert r["state"] == "profit"
            assert D(r["trigger"]["total"]) == qty * (level - entry)
            assert r["residual"] == 0 and len(record["totals"]) == 4
            for row in record["totals"]:
                assert (
                    row["remaining"] == "0"
                    and D(row["filled"]) == lots[row["symbol"]][0]
                )
            for t in c.owner, c.peer:
                assert c.read(t)["status"]["lots"] == 0
                assert c.wallet(t, "futures") == 800
            c.verify()
            f.cli("audit-perp-closes")
            print(
                "Fresh public marks for BTC, ETH, SOL and BNB. Site-only ETH print, total",
                r["trigger"]["total"],
                "USDT. Closed all four at entry on the local book, realized 0, wallets reconciled.",
            )
        finally:
            c.doCleanups()


if __name__ == "__main__":
    run()
