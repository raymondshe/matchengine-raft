"""Reprice four coins and eight live reservations in a disposable loopback ledger."""

import os
import time
from decimal import ROUND_CEILING, ROUND_DOWN
from decimal import Decimal as D
from unittest.mock import patch
from urllib.parse import urlsplit

from fixture import Instance
from run_grid_market import STEPS
from run_sandbox_perp import SOURCE
from test_platform import PlatformCase
from test_portfolio import HOLDS, ROOT

GRANTS = {"BTC": D(".01"), "ETH": D(".5"), "BNB": D(2), "SOL": D(10)}


def atoms(value):
    return value.quantize(D(".00000001"), ROUND_DOWN)


def verify(f, token, lots, started, sign, reservations):
    r = f.api(ROOT, token)
    assert r["reconciled"] and r["validUntilMs"] > r["serverMs"]
    assert len(r["quotes"]) == len(GRANTS) + len(lots)
    assert all(
        q["fresh"] and started < q["observedMs"] <= r["serverMs"] for q in r["quotes"]
    )
    prices = {(q["symbol"], q["venue"]): D(q["price"]) for q in r["quotes"]}
    gross = D(1000) + sum(
        atoms(prices[sym, "spot"] * qty) for sym, qty in GRANTS.items()
    )
    pnl = {
        sym: sign * atoms((prices[sym, "perp"] - entry) * qty)
        for sym, (qty, entry) in lots.items()
    }
    assert {p["symbol"]: D(p["unrealized"]) for p in r["positions"]} == pnl
    profit = sum(pnl.values(), D(0))
    assert {k: D(v) for k, v in r["total"].items()} == {
        "gross": gross,
        "debt": 0,
        "unrealized": profit,
        "net": gross + profit,
    }
    assert sum(i["locks"] for i in r["items"]) == reservations
    for wallet, source, count in [
        ("spot", "order", reservations - len(lots)),
        ("futures", "position", len(lots)),
    ]:
        locks = f.api(HOLDS + "?wallet=" + wallet + "&asset=USDT", token)
        assert locks["count"] == len(locks["items"]) == count
        assert all(i["source"] == source for i in locks["items"])
        assert D(locks["held"]) == sum(D(i["amount"]) for i in locks["items"])
    print(
        "quotes",
        len(prices),
        "gross",
        gross,
        "open PnL",
        profit,
        "reservations",
        reservations,
        flush=True,
    )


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
        case.sandbox, case.f = True, f
        a, _, _ = case.user("wallet-bids")
        b, _, _ = case.user("wallet-asks")
        for token in a, b:
            f.cmd(token, "sandbox_fund")
            f.cmd(token, "sandbox_trade_assets")
            case.move(token, "spot", 300)
            case.move(token, "futures", 400)

        def quote(venue, sym):
            def ready():
                market = (
                    f.api("/market?venue=" + venue + "&symbol=" + sym).get("mark") or {}
                )
                return market.get("fresh") and market["atMs"] > started

            case.wait_for(ready, 45)
            market = f.api("/market?venue=" + venue + "&symbol=" + sym)["mark"]
            if venue == "perp":
                assert market["source"] == SOURCE
            return D(market["price"])

        lots, orders = {}, []
        for sym, step in STEPS.items():
            spot = (quote("spot", sym) * D(".98")).quantize(D(".01"))
            size = (D(12) / spot).quantize(D(step), ROUND_CEILING)
            orders.append(case.order(a, "buy", size, spot, sym=sym)["id"])
            entry = (quote("perp", sym) * D(".999")).quantize(D(".01"))
            qty = (D(30) / entry).quantize(D(".0001"), ROUND_CEILING)
            fields = {"venue": "perp", "sym": sym, "leverage": 5}
            case.order(a, "buy", qty, entry, **fields)
            assert D(case.order(b, "sell", qty, entry, **fields)["filled"]) == qty
            lots[sym] = (qty, entry)
        verify(f, a, lots, started, 1, 8)
        verify(f, b, lots, started, -1, 4)
        for key in orders:
            f.cmd(a, "cancel_order", id=key)
        for lot in case.me(a)["contracts"]:
            sym = lot["symbol"]
            qty, entry = lots[sym]
            fields = {
                "venue": "perp",
                "sym": sym,
                "leverage": 5,
                "intent": "close",
                "contract": lot["id"],
            }
            case.order(a, "sell", qty, entry, **fields)
            assert D(case.order(b, "buy", qty, entry, **fields)["filled"]) == qty
        for token in a, b:
            verify(f, token, {}, started, 0, 0)
        for cmd in (
            "audit-wallets",
            "audit-spot-settlements",
            "audit-perp-closes",
            "audit-order-limits",
        ):
            f.cli(cmd)


if __name__ == "__main__":
    run()
