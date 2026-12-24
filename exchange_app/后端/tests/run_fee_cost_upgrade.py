"""Audit pre-statement orders and preserve the new snapshot across a signed handoff."""

import argparse
import os
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_exit_targets import Targets
    from test_ledger_recovery import command
    from test_position_exits import leg

    t = Targets()
    try:
        with patch.object(fixture, "BIN", previous):
            t.setUp()
            f = t.f
            plan = t.send(t.body(t.quote(target="4"), sizeMode="all"))["id"]
            t.post(t.c, "buy", "0.4", "103.5")
            t.mark(105)
            oid = t.plan(plan)["order"]["id"]
            ticket = f.cmd(
                t.a,
                "ticket",
                receipt={"type": "order", "id": oid},
                body="核对未成交余量",
            )["id"]
            path = "/tickets/" + ticket + "/messages"
            original = f.api(path, t.a)["caseReceipt"]
            assert "feeCosts" not in original["initial"]
            assert original["current"]["filled"] == "0.4"
            balances = t.me(t.a)["wallets"]
            f.stop()
        f.start()
        assert t.me(t.a)["wallets"] == balances
        before = f.api(path, t.a)["caseReceipt"]
        assert original["initial"] == before["initial"]
        assert (
            before["current"]["feeCosts"]
            == f.api("/fees/costs?order=" + oid, t.a)["summary"]
        )
        assert command(f, "audit-support")["mismatches"] == 0
        nextplan = f.cmd(
            t.a,
            "position_exit",
            symbol="SOL",
            contract=t.lot,
            expectedLatest=plan,
            sizeMode="all",
            workingType="mark",
            takeProfit=leg(106, 105),
        )["id"]
        t.post(t.c, "buy", "0.3", 105)
        t.mark(106)
        limit = t.plan(nextplan)["order"]["id"]
        latest = f.cmd(
            t.a, "ticket", receipt={"type": "order", "id": limit}, body="请核对本次成交"
        )["id"]
        t.post(t.c, "buy", "0.3", 105)
        second = "/tickets/" + latest + "/messages"
        revised = f.api(second, t.a)["caseReceipt"]
        old = revised["initial"]["feeCosts"]
        live = revised["current"]["feeCosts"]
        assert (
            old["currencies"][0]["count"] == 1 and live["currencies"][0]["count"] == 2
        )
        assert live == f.api("/fees/costs?order=" + limit, t.a)["summary"]
        assert revised["current"]["closeSettlement"]["quantity"] == "0.6"
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert f.api(path, t.a)["caseReceipt"] == before
        assert f.api(second, t.a)["caseReceipt"] == revised
        for audit in (
            "audit-wallets",
            "audit-exit-coverage",
            "audit-support",
            "audit-perp-closes",
            "audit-trade-fees",
        ):
            f.cli(audit)
        print(
            "Old support receipt preserved. Signed ledger restored exact order and both snapshots before and after the later fill."
        )
    finally:
        t.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    opts = parser.parse_args()
    run(opts.previous.resolve(strict=True), opts.current.resolve(strict=True))
