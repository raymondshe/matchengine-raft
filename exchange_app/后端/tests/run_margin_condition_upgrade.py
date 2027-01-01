"""Restore old and new signed ledgers and preserve historical conditions, loans and batch receipts."""

import json
import sqlite3
import subprocess
from argparse import ArgumentParser
from contextlib import closing
from pathlib import Path

import fixture
from test_margin_conditions import CreditCase, WALLET
from test_spot_conditions import leg

TABLES = (
    "spot_margin_plans",
    "spot_margin_legs",
    "spot_margin_events",
    "spot_margin_allocations",
    "spot_margin_adjustments",
    "spot_list_margin_terms",
)


def main(previous):
    current = fixture.BIN
    case = CreditCase()
    try:
        fixture.BIN = previous
        case.setUp()
        f = case.f
        case.collateral(cash=500, eth=".3")
        case.loan("USDT", 20)
        legacy = f.cmd(
            case.a,
            "spot_condition",
            wallet="margin",
            side="buy",
            symbol="ETH",
            quantity=".1",
            takeProfit=leg("maker", 1950),
            stopLoss=leg("limit", 2100, 2050),
        )
        row = case.row(legacy["id"])
        f.cmd(
            case.a,
            "reduce_spot_condition",
            id=legacy["id"],
            remaining=".08",
            expected=row["reductionTerms"],
        )
        case.order(case.a, "buy", ".01", 1900, wallet="margin")
        q = f.api(
            "/orders/cancel-all/quote",
            case.a,
            dict(wallet=WALLET, symbol="ETH", side="buy", category="orders"),
        )
        f.cmd(
            case.a, "cancel_all_orders", nonce=q["id"], authorization=q["authorization"]
        )
        combo = f.cmd(
            case.a,
            "spot_order_list",
            wallet="margin",
            venue="spot",
            side="buy",
            symbol="ETH",
            type="limit",
            quantity=".03",
            price="1850",
            followUp=dict(
                sizing="fixed",
                quantity=".03",
                takeProfit=leg("maker", 2000),
                stopLoss=leg("limit", 1750, 1800),
            ),
        )

        def snapshot(path):
            with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
                assert not db.execute("PRAGMA foreign_key_check").fetchall()
                return {
                    t: db.execute("SELECT * FROM " + t + " ORDER BY 1,2").fetchall()
                    for t in (
                        "orders",
                        "loans",
                        "margin_loan_events",
                        "wallets",
                        "movements",
                        "order_cancel_items",
                        "spot_plans",
                        "fills",
                        "spot_order_lists",
                        "spot_condition_reductions",
                    )
                }

        def run(binary, *args, db=None):
            result = subprocess.run(
                [binary, *map(str, args)],
                capture_output=True,
                text=True,
                timeout=60,
                env={**f.env, "EXCHANGE_DB": str(db or f.db)},
            )
            assert result.returncode == 0, (args[0], result.stderr[-500:])
            return json.loads(result.stdout)

        before = snapshot(f.db)
        assert len(before["order_cancel_items"]) == 1
        key = f.path / "recovery-key"
        recipient = run(previous, "ledger-recovery-key", key)["recipient"]
        authority = run(previous, "ledger-backup-authority")["authority"]
        run(previous, "backup-ledger", recipient, f.path / "before")
        restored = run(
            current,
            "restore-ledger",
            f.path / "before",
            authority,
            key,
            f.path / "old-review",
        )
        old = f.path / "old-review/exchange.sqlite3"
        assert (
            restored["state"] == "review"
            and restored["mismatches"] == 0
            and before == snapshot(old)
        )
        assert run(current, "audit-margin-conditions", db=old)["historical"]
        f.stop()
        fixture.BIN = current
        f.start()
        assert snapshot(f.db) == before
        assert "marginCredit" not in case.row(legacy["id"])
        assert (
            "pendingMargin"
            not in f.api("/spot/order-lists?id=" + combo["id"], case.a)["items"][0]
        )
        assert f.api("/margin/conditions/audit", case.admin)["plans"] == 0
        assert (
            f.api("/orders/cancel-all/" + q["id"] + "/audit", case.admin)["mismatches"]
            == 0
        )
        case.a, case.uid, case.credentials = case.user("upgraded-borrower")
        case.collateral()
        plan = case.place(**case.terms())["id"]
        terms = case.row(plan)["reductionTerms"]
        f.cmd(case.a, "reduce_spot_condition", id=plan, remaining=".08", expected=terms)
        case.cancel(plan)
        q = f.api("/margin/conditions/audit", case.admin)
        assert q["plans"] == 1 and q["allocations"] > 0 and q["mismatches"] == 0
        run(current, "backup-ledger", recipient, f.path / "after")
        recovered = run(
            current,
            "restore-ledger",
            f.path / "after",
            authority,
            key,
            f.path / "new-review",
        )
        copy = f.path / "new-review/exchange.sqlite3"
        assert recovered["state"] == "review" and recovered["mismatches"] == 0
        assert run(current, "audit-margin-conditions", db=copy) == q
        with closing(sqlite3.connect(copy.as_uri() + "?mode=ro", uri=True)) as db:
            for table in TABLES:
                assert db.execute(
                    "SELECT count(*) FROM sqlite_schema WHERE tbl_name=? AND name GLOB 'ledger_write_guard_*'",
                    (table,),
                ).fetchone() == (3,)
        f.stop()
        f.start()
        assert case.row(plan)["state"] == "cancelled"
        case.audit()
        case.tearDown()
        print(
            json.dumps(
                dict(
                    signedRestores=2,
                    legacyBorrowing=20,
                    retainedBatchRows=1,
                    protectedNewTables=6,
                    ledgerDifferences=0,
                )
            )
        )
    finally:
        case.doCleanups()
        fixture.BIN = current


if __name__ == "__main__":
    parser = ArgumentParser()
    parser.add_argument("previous", type=Path)
    main(parser.parse_args().previous.resolve())
