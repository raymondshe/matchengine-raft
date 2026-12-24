"""Upgrade a ledger with partial fills, then independently restore and recompute FIFO."""

import os
import sys
from pathlib import Path
from unittest.mock import patch


def main():
    previous, current = (Path(x).resolve(strict=True) for x in sys.argv[1:])
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_spot_basis import report
    from test_spot_deliveries import SpotDeliveries

    t = SpotDeliveries()
    try:
        with patch.object(fixture, "BIN", previous):
            t.setUp()
            f = t.f
            t.fees(500, 1000)
            for _ in range(22):
                t.match(".01")
            t.credit(t.s, 250)
            t.move(t.s, "spot", "250")
            t.order(t.s, "buy", ".1", 2100)
            t.order(t.b, "sell", ".1", 2100)
            t.move(t.b, "funding", "0.05", "ETH", "spot")
            t.move(t.b, "margin:ETH", "0.05", "ETH", "funding")
            t.move(t.b, "spot", "0.05", "ETH", "margin:ETH")
            old = t.me(t.b)["wallets"]
            f.stop()
        f.start()
        assert old == t.me(t.b)["wallets"]
        first = report(t)
        assert first["summary"]["total"] == "0.11978" and first["count"] == 25
        second = report(t, cursor=first["next"])
        assert len(second["items"]) == 5
        assert (
            first["summary"]["known"] == "0.11978"
            and first["summary"]["unknown"] == "0"
        )
        credit = first["items"][0]["seq"]
        received = report(t, view="received", event=credit)
        rank = received["items"][0]["rank"]
        trace = report(t, view="path", event=rank)
        assert trace["count"] == 3
        event = next(r["seq"] for r in first["items"] if r["kind"] == "sell")
        origins = report(t, view="sources", event=event)
        assert len(origins["items"]) == 11
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert t.me(t.b)["wallets"] == old
        for expected, params in [
            (first, {}),
            (received, {"view": "received", "event": credit}),
            (trace, {"view": "path", "event": rank}),
            (second, {"cursor": first["next"]}),
            (origins, {"view": "sources", "event": event}),
        ]:
            live = report(t, **params)
            for field in ("owner", "through", "count", "items", "target", "next"):
                assert live[field] == expected[field], field
            for field in (
                "free",
                "held",
                "known",
                "unknown",
                "cost",
                "realized",
                "saleCost",
                "sold",
                "average",
                "lots",
            ):
                assert live["summary"][field] == expected["summary"][field], field
        t.totals()
        f.cli("audit-wallets")
        print(
            "Prior balances, three transfer steps, partial sell, 11 matched costs and signed page replay after handoff verified."
        )
    finally:
        t.doCleanups()


if __name__ == "__main__":
    main()
