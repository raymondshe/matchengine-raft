"""Check historical XLAN burns and support receipts, mixed binaries, and encrypted recovery using throwaway accounts."""

import argparse
import os
import sqlite3
from contextlib import closing
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_c2c_incoming import second_service
    from test_ledger_recovery import command
    from test_xlan import PlatformCredits

    case = PlatformCredits()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f = case.f
            case.spot()
            case.choose(case.s, "auto")
            order = case.order(case.s, "sell", ".6", 2000)["id"]

            def fill():
                case.order(case.b, "buy", ".1", 2000)
                return case.page(case.s)["items"][0]

            assert fill()["delta"] == "0.005"
            old_receipt = fill()
            assert old_receipt["delta"] == "-0.005"
            ticket = f.cmd(
                case.s,
                "ticket",
                receipt=dict(type="xlan", id=old_receipt["id"]),
                body="升级前已抵扣",
            )["id"]

            def proof():
                return f.api("/tickets/" + ticket + "/messages", case.s)["caseReceipt"][
                    "initial"
                ]

            before = proof()
            f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            assert not db.execute(
                "SELECT 1 FROM sqlite_schema WHERE name='xlan_limits_start'"
            ).fetchone()
        assert command(f, "audit-trade-fees")["mismatches"] == 0
        assert command(f, "audit-wallets")["mismatches"] == 0
        f.start()
        p = case.page(case.s)
        assert p["scopes"] == dict.fromkeys(["spot", "margin", "perp"], "auto")
        assert p["budget"]["used"] == "0.005"
        assert p["items"][0] == old_receipt and proof() == before
        assert case.audit()["entries"] == 2
        f.cmd(
            case.s,
            "set_xlan_rules",
            expected=p["revision"],
            spot="auto",
            margin="off",
            perp="earn",
            reserve="0",
            dailyLimit="0.006",
        )
        # A stale binary cannot reset the rules or debit more than permitted.
        with patch.object(fixture, "BIN", previous), second_service(f) as old:
            old.cmd(
                case.s,
                "set_xlan_mode",
                mode="off",
                expected=case.page(case.s)["revision"],
                want=500,
            )
            old.cmd(
                case.b,
                "order",
                side="buy",
                quantity=".1",
                price="2000",
                symbol="ETH",
                venue="spot",
                type="limit",
                want=500,
            )
        assert case.sql("SELECT COUNT(*) FROM fills") == [(2,)]
        assert fill()["delta"] == "0.005"
        record = fill()
        assert record["order"] == order and record["refund"] == "0.001"
        assert (
            record["budget"]["usedBefore"] == "0.005" and record["limitedBy"] == "daily"
        )
        assert case.audit()["entries"] == 4
        recovery = keys(f)
        f.stop()
        handoff(f, *recovery)
        assert case.page(case.s)["items"][0] == record and proof() == before
        final = fill()
        assert final["state"] == "earned" and final["budget"]["usedAfter"] == "0.006"
        assert case.audit()["entries"] == 5
        case.tearDown()
        print(
            "Pre-upgrade XLAN spends counted, legacy settings and orders refused, exact budget restored with ticket proofs."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
