"""Refund a historical payment and verify signed backup, handoff and idempotency."""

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
    from test_ledger_recovery import command
    from test_pay_refunds import BASE, Refunds, pay

    case = Refunds()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f = case.f
            original = case.origin()
            tid = f.cmd(
                case.a,
                "ticket",
                receipt=dict(type="wallet_pay", id=original["id"]),
                body="旧收付凭证",
            )["id"]

            def previous_card():
                return f.api("/tickets/" + tid + "/messages", case.a)["caseReceipt"]

            card = previous_card()
            assert "refundsEnabled" not in f.api(pay.BASE, case.b)
            f.stop()
        for check in ("audit-wallets", "audit-support"):
            assert command(f, check)["mismatches"] == 0
        with closing(sqlite3.connect(f"file:{f.db}?mode=ro", uri=True)) as db:
            assert db.execute(
                "SELECT count(*) FROM sqlite_schema WHERE name GLOB 'pay_refund*'"
            ).fetchone() == (0,)
        f.start()
        assert previous_card() == card
        q = case.preview(original)["terms"]
        closed = case.proof(q)
        assert f.api(BASE + "/resolve", case.b, q, closed[0])["closed"]
        k, p = case.proof(q)
        receipt = case.post(k, p)
        assert previous_card() == card
        case.check(1)
        # Partial destruction cannot be treated as a historical ledger, even
        # when the sealed ticket refers to an ordinary payment.
        damaged = f.path / "refund-archive-incomplete.sqlite3"
        with (
            closing(sqlite3.connect(f.db)) as source,
            closing(sqlite3.connect(damaged)) as copy,
        ):
            source.backup(copy)
            copy.executescript(
                "DROP TABLE pay_refund_closed;DROP TABLE pay_refunds;DROP TRIGGER pr_late;"
            )
        for domain in ("audit-wallets", "audit-support"):
            command(f, domain, db=damaged, ok=False)
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert case.post(k, p) == receipt
        case.post(*closed, want=422)
        assert f.api(BASE + "/resolve", case.b, q, closed[0])["closed"]
        assert previous_card() == card
        rest = case.preview(original, "2.2")["terms"]
        assert rest["prior"] == "1.2"
        assert case.post(*case.proof(rest))["refund"]["remaining"] == "0"
        assert case.wallet(case.a) == 25 and case.wallet(case.b) == 0
        assert previous_card() == card
        case.check(2)
        case.tearDown()
        print(
            "Historical payment, sealed support receipt, closed operation, signed handoff and full repayment passed."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
