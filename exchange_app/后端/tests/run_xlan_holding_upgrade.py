"""Exercise an old XLAN account, live orders, pool locks and signed ledger recovery."""

import argparse
import os
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_c2c_incoming import second_service
    from test_ledger_recovery import command
    from test_xlan_holding import HoldingRules

    case = HoldingRules()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f = case.f
            case.start()
            case.enable()
            case.buy(".6")
            case.credit(case.admin, 100)
            case.pool = case.post(case.preview())["pool"]
            case.act(case.b, "stake", amount=".02")
            case.apply(reserve=".003", dailyLimit=".03")
            order = case.order(case.s, "sell", ".2", 2000)["id"]
            old = case.data()
            assert old["locked"] == "0.02" and "holdingLevels" not in old
            ticket = f.cmd(
                case.b,
                "ticket",
                receipt=dict(type="xlan", id=old["items"][0]["id"]),
                body="请核对这笔 XLAN",
            )["id"]

            def proof():
                return f.api("/tickets/" + ticket + "/messages", case.b)["caseReceipt"][
                    "initial"
                ]

            before = proof()
            f.stop()
        for check in ("audit-wallets", "audit-trade-fees"):
            assert command(f, check)["mismatches"] == 0
        f.start()
        p = case.data()
        assert all(
            p[k] == old[k]
            for k in (
                "items",
                "changes",
                "revision",
                "scopes",
                "reserve",
                "dailyLimit",
                "available",
                "locked",
                "total",
            )
        )
        assert p["budget"]["spendable"] == "0.03" and proof() == before
        case.apply(reserve=".003", dailyLimit=".03", holdingRule="follow")

        def fill():
            case.order(case.b, "buy", ".1", 2000)
            return case.data()["items"][0]

        # Processes still running the previous build cannot clear a new rule
        # or charge an XLAN fee without the proof for this settlement.
        protected = case.data()
        with patch.object(fixture, "BIN", previous), second_service(f) as stale:
            stale.cmd(
                case.b,
                "set_xlan_rules",
                expected=protected["revision"],
                spot="auto",
                margin="earn",
                perp="off",
                reserve="0",
                dailyLimit=None,
                want=500,
            )
            stale.cmd(
                case.b,
                "order",
                symbol="ETH",
                venue="spot",
                type="limit",
                price="2000",
                quantity=".1",
                side="buy",
                want=500,
            )
        assert case.data()["revision"] == protected["revision"]
        assert case.data()["items"] == old["items"] and proof() == before
        assert case.sql("SELECT remaining FROM orders WHERE id=?", (order,)) == [
            (20000000,)
        ]
        first = fill()
        assert first["delta"] == "-0.01" and first["limitedBy"] == "holding"
        assert first["budget"]["holding"]["keepFree"] == "0.03"
        assert case.data()["total"] == "0.05"
        recovery = keys(f)
        f.stop()
        handoff(f, *recovery)
        assert case.data()["items"] == [first, *old["items"]] and proof() == before
        assert (
            case.data()["holdingRule"] == "follow"
            and case.data()["budget"]["spendable"] == "0"
        )
        final = fill()
        assert final["delta"] == "0.01" and final["limitedBy"] == "holding"
        assert (
            case.data()["total"] == "0.06" and case.data()["budget"]["used"] == "0.01"
        )
        assert case.check()["entries"] == 3
        assert case.sql(
            "SELECT COUNT(*) FROM orders WHERE id=? AND quantity=20000000 AND remaining=0",
            (order,),
        ) == [(1,)]
        case.tearDown()
        print(
            "Legacy budgets, locked holdings, fee proof, open order and support verified through signed restore."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
