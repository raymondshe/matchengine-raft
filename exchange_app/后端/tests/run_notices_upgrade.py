"""Check the notification baseline on an old ledger and after secure handoff."""

import os
import sqlite3
import sys
from contextlib import closing
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_ledger_recovery import command
    from test_notices import SNAPSHOT, Notices

    case = Notices()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f = case.f
            case.order(case.a, "sell", ".1", 2000)
            case.order(case.b, "buy", ".01", 2000)
            assert "notices" not in case.snap()
            legacy = f.api(SNAPSHOT, case.a)["accountStream"]
            saved = case.me(case.a)["wallets"]
            with closing(sqlite3.connect(f.db)) as db:
                assert db.execute(
                    "SELECT count(*) FROM sqlite_schema WHERE name='notice_epoch'"
                ).fetchone() == (0,)
            f.stop()
        assert command(f, "audit-wallets")["mismatches"] == 0
        f.start()
        assert legacy == f.api(SNAPSHOT, case.a)["accountStream"]
        assert saved == case.me(case.a)["wallets"]
        for lane in ("trades", "funds"):
            items = case.page(lane)["items"]
            assert items and all(row["read"] for row in items)
            assert not case.page(lane, unread="true")["items"]
        case.order(case.b, "buy", ".01", 2000)
        case.order(case.b, "buy", ".02", 2000)
        case.move(case.a, "spot", "10")
        trades = case.page("trades", unread="true")["items"]
        cash = case.page()["items"]
        assert len(trades) == 2 and len([i for i in cash if not i["read"]]) == 2
        case.mark(trades[0]["key"], "trades")
        case.mark(cash[0]["key"], through=True)
        case.mute("1", True, "trades")
        state = case.snap()
        assert state["notices"]["trades"] == dict(unread=True, muted=True, revision="2")
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert case.snap() == state
        assert case.page("trades", unread="true")["items"] == trades[1:]
        assert not case.page(unread="true")["items"]
        case.order(case.b, "buy", ".03", 2000)
        case.mark(trades[0]["key"], "trades", True)
        unread = case.page("trades", unread="true")["items"]
        assert len(unread) == 1 and unread[0]["item"]["quantity"] == "0.03"
        f.cli("audit-wallets")
        f.cli("audit-spot-settlements")
        case.tearDown()
        print(
            "Historical cutoff, opt-in compatibility, read exceptions, preferences and signed ledger handoff passed."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    run(*(Path(name).resolve(strict=True) for name in sys.argv[1:3]))
