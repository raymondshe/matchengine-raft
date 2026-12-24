"""Upgrade and restore a hedged, signed perpetual ledger without changing risk inputs."""

import os
import sys
from pathlib import Path
from unittest.mock import patch


def main():
    previous, current = (Path(x).resolve(strict=True) for x in sys.argv[1:])
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_exposure import detail, moved, report
    from test_leverage_batches import BatchCase

    t = BatchCase()
    try:
        with patch.object(fixture, "BIN", previous):
            t.setUp()
            f = t.f
            old = t.me(t.a)["wallets"]
            f.stop()
        f.start()
        assert old == t.me(t.a)["wallets"]
        params = dict(scenario=moved(), detail=detail())
        first = report(t, **params)
        assert first["total"]["trial"]["critical"] == 1
        assert first["total"]["live"]["notional"] == "200"
        assert first["items"][0]["id"] == t.buy
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert old == t.me(t.a)["wallets"]
        restored = report(t, snapshot=first["snapshot"], **params)
        for field in (
            "snapshot",
            "owner",
            "scenario",
            "groups",
            "total",
            "items",
            "detail",
        ):
            assert restored[field] == first[field], field
        assert (
            report(t, scenario=moved(), detail=detail("short"))["total"]
            == first["total"]
        )
        t.audit()
        f.cli("audit-wallets")
        print("Restored both directions, wallets, marks, scenario and signed snapshot.")
    finally:
        t.doCleanups()


if __name__ == "__main__":
    main()
