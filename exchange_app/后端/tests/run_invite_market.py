"""Public market references only. Orders and both sides of every fill stay on a disposable local book."""

import os
import time
from decimal import ROUND_CEILING
from decimal import Decimal as D
from unittest.mock import patch
from urllib.parse import urlsplit

import fixture
from run_sandbox_perp import PAIRS, SOURCE
from test_invites import Invites


def main():
    c = Invites()
    with patch.dict(os.environ, EXCHANGE_SANDBOX_PERP_PROVIDER="bitget"):
        try:
            with patch(
                "test_trade_commissions.Instance",
                lambda: fixture.Instance(sandbox=True),
            ):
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
            c.prepare(spot=4, perp=3)
            peer, _, _ = c.user("local-perp-counterparty")
            for t in [peer, c.b]:
                f.cmd(t, "sandbox_fund")
                c.move(t, "futures", 800)
            for sym in PAIRS:
                route = "/market?venue=perp&symbol=" + sym

                def ready(url=route):
                    m = f.api(url).get("mark") or {}
                    return (
                        m.get("fresh") and m["atMs"] > started and m["source"] == SOURCE
                    )

                c.wait_for(ready, 45)
                market = f.api(route)
                mark = D(market["mark"]["price"]).quantize(D(".01"))
                q = (D(40) / mark).quantize(
                    D(market["rules"]["quantityStep"]), ROUND_CEILING
                )
                c.publish(200, 500, "perp", sym)
                args = {"venue": "perp", "sym": sym, "leverage": 5}
                c.order(c.b, "buy", q, mark, **args)
                assert c.order(peer, "sell", q, mark, **args)["state"] == "filled"
                position = f.api("/positions/risk?symbol=" + sym + "USDT", c.b)[
                    "selected"
                ]["id"]
                c.order(peer, "buy", q, mark, intent="close", contract=position, **args)
                assert (
                    c.order(
                        c.b, "sell", q, mark, intent="close", contract=position, **args
                    )["state"]
                    == "filled"
                )
            rows = c.desk()["items"]
            assert len(rows) == 8 and {r["symbol"] for r in rows} == set(PAIRS)
            a = b = 0
            for x in rows:
                atoms = int(D(x["basis"]) * 10**8)
                assert x["reason"] == "ok" and x["share"] == 3 and x["asset"] == "USDT"
                assert D(x["inviter"]) * 10**8 == atoms * 7 // 100
                assert D(x["friend"]) * 10**8 == atoms * 3 // 100
                a += atoms * 7 // 100
                b += atoms * 3 // 100
            assert c.wallet(c.b) == D(200) + D(b) / 10**8
            assert (
                c.mine()["summary"]["totals"]
                and D(c.mine()["summary"]["totals"][0]["inviter"]) == D(a) / 10**8
            )
            for t in (c.b, peer):
                assert f.api("/positions/pnl-targets", t)["status"]["lots"] == 0
            c.verify(8)
            print(
                "Local perpetual round trips with fresh public marks",
                PAIRS,
                "inviter/guest USDT",
                D(a) / 10**8,
                D(b) / 10**8,
            )
        finally:
            c.doCleanups()


if __name__ == "__main__":
    main()
