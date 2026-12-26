"""Upgrade live protection, restore carried tiered exits, and keep the old ticket and authority."""

import argparse
import os
import sqlite3
import uuid
from contextlib import closing
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_exit_ladder import Ladder

    case = Ladder()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f, t = case.f, case.long
            existing = case.protect(size=".3")["id"]
            trail = case.protect(
                size=".2", strategy="trailing", callbackRate="3", stopLoss=None
            )["id"]
            order = case.place(case.other, "buy", ".1", 90)["id"]
            old = f.cmd(
                case.other,
                "ticket",
                receipt={"type": "order", "id": order},
                body="核对旧委托",
            )["id"]
            path = "/tickets/" + old + "/messages"
            ticket = f.api(path, case.other)["caseReceipt"]
            before = case.me(t)["wallets"]
            assert "exitLadder" not in case.current()
            f.stop()
        f.start()
        assert case.me(t)["wallets"] == before
        after = case.current()
        assert (
            after["exitPlan"]["id"] == existing and after["trailingPlan"]["id"] == trail
        )
        assert after["exitLadder"]["levels"] == []
        assert f.api(path, case.other)["caseReceipt"] == ticket
        v = case.draft(protect=True)
        key = uuid.uuid4().hex
        ack = case.post(v, key=key)
        ref = {"type": "exit_ladder", "id": ack["id"]}
        ticketid = f.cmd(t, "ticket", receipt=ref, body="核对三档数量")["id"]
        case.passive(size=".65")
        currentpath = "/tickets/" + ticketid + "/messages"
        receipt = f.api(currentpath, t)["caseReceipt"]
        rows = case.group(ack["id"])
        assert len(rows) == 5
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("PRAGMA foreign_key_check").fetchone() is None
            assert db.execute(
                "SELECT COUNT(*) FROM exit_plans WHERE tier=0 AND state='armed'"
            ).fetchone() == (2,)
        case.audit(1)
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert case.post(v, key=key) == ack
        assert case.group(ack["id"]) == rows
        assert f.api(path, case.other)["caseReceipt"] == ticket
        assert f.api(currentpath, t)["caseReceipt"] == receipt
        assert case.current()["exitPlan"]["id"] == existing
        assert (
            f.cmd(t, "cancel_position_exit", id=ack["id"], scope="ladder")["cancelled"]
            == 4
        )
        assert case.current()["trailingPlan"]["id"] == trail
        assert case.audit(1)["active"] == 2
        f.cli("audit-support")
        print(
            "Upgraded independent fixed/trailing protection and old support receipt; sealed handoff restored tiered protection on two lots, case and retry."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
