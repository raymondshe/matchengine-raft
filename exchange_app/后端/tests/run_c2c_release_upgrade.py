"""Upgrade an actual signed pre-followup ledger with known and missing payment timestamps."""

import json
import sqlite3
import subprocess
from argparse import ArgumentParser
from contextlib import closing
from pathlib import Path

import fixture
from test_c2c_ads import AdHelpers


def main(previous):
    current = fixture.BIN
    fixture.BIN = previous
    case = AdHelpers()
    try:
        case.setUp()
        f = case.f
        seller, mid = case.merchant("historical-seller")
        buyer, _, _ = case.user("historical-buyer")
        ad = case.ad(seller, "7")

        def order():
            return f.cmd(buyer, "p2p_order", ad=ad, channel="bank", quantity="2")["id"]

        completed, known, missing, unpaid = [order() for _ in range(4)]
        for oid in (completed, known, missing):
            f.cmd(buyer, "p2p_step", id=oid, step="paid")
        f.release(seller, completed)
        with closing(sqlite3.connect(f.db)) as db, db:
            # Model an order that predates the event log on the previous executable.
            db.execute("DELETE FROM c2c_order_events WHERE order_id=?", (missing,))
        state = case.read(seller, known)
        assert "releaseWait" not in state

        def run(binary, *args, db=None):
            env = {**f.env, "EXCHANGE_DB": str(db or f.db)}
            response = subprocess.run(
                [binary, *map(str, args)],
                env=env,
                capture_output=True,
                text=True,
                timeout=75,
            )
            assert response.returncode == 0, (args[0], response.stderr[-500:])
            return json.loads(response.stdout.splitlines()[-1])

        key = f.path / "before.agekey"
        dest = run(previous, "ledger-recovery-key", key)["recipient"]
        pin = run(previous, "ledger-backup-authority")["authority"]
        run(previous, "backup-ledger", dest, f.path / "before")
        old = run(
            current,
            "restore-ledger",
            f.path / "before",
            pin,
            key,
            f.path / "old-review",
        )
        assert old["state"] == "review" and old["mismatches"] == 0
        balances = (
            case.wallet(buyer),
            case.wallet(seller),
            case.wallet(seller, "merchant_bond", field="held"),
        )
        f.stop()
        fixture.BIN = current
        f.start()
        w = case.read(seller, known)["releaseWait"]
        assert (
            w["migrated"]
            and w["items"] == []
            and w["startedMs"] == state["events"][-1]["at"]
        )
        absent = case.read(seller, missing)["releaseWait"]
        assert (
            absent["migrated"]
            and absent["startedMs"] is None
            and absent["nextAtMs"] == 0
            and not absent["items"]
        )
        assert "releaseWait" not in case.read(seller, unpaid)
        assert {
            r["id"] for r in f.api("/c2c/orders?state=release_inbox", seller)["items"]
        } == {known, missing}
        assert (
            case.wallet(buyer),
            case.wallet(seller),
            case.wallet(seller, "merchant_bond", field="held"),
        ) == balances
        assert (
            f.api("/c2c/market?owner=" + mid)["shop"]["timings30d"]["release"][
                "samples"
            ]
            == 1
        )
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*) FROM c2c_release_notices"
            ).fetchone() == (0,)
        f.cmd(
            buyer,
            "c2c_release_remind",
            id=missing,
            period=absent["period"],
            previousReminder="0",
        )
        f.release(seller, missing)
        f.cmd(buyer, "p2p_step", id=unpaid, step="paid")
        f.release(seller, known)
        assert (
            f.api("/c2c/market?owner=" + mid)["shop"]["timings30d"]["release"][
                "samples"
            ]
            == 2
        )
        run(current, "backup-ledger", dest, f.path / "after")
        protected = run(
            current, "restore-ledger", f.path / "after", pin, key, f.path / "new-review"
        )
        assert protected["state"] == "review" and protected["mismatches"] == 0
        with closing(sqlite3.connect(f.path / "new-review/exchange.sqlite3")) as db, db:
            for table in (
                "c2c_release_epoch",
                "c2c_release_periods",
                "c2c_release_notices",
                "c2c_merchant_timings",
                "c2c_timing_days",
            ):
                assert db.execute(
                    "SELECT count(*) FROM sqlite_schema WHERE tbl_name=? AND name GLOB 'ledger_write_guard_*'",
                    (table,),
                ).fetchone() == (3,)
            assert db.execute(
                "SELECT count(*) FROM c2c_release_notices"
            ).fetchone() == (2,)
        f.stop()
        f.start()
        assert len(f.api("/c2c/release-queue", case.admin)["items"]) == 1
        assert case.audit()["summary"]["mismatches"] == 0
        case.tearDown()
        print(
            json.dumps(
                dict(
                    priorOrders=4,
                    migratedWaiting=2,
                    missingTimePreserved=1,
                    retrospectiveMail=0,
                    signedRestores=2,
                    guardedNewTables=5,
                    mismatches=0,
                )
            )
        )
    finally:
        case.doCleanups()
        fixture.BIN = current


if __name__ == "__main__":
    args = ArgumentParser()
    args.add_argument("previous", type=Path)
    main(args.parse_args().previous.resolve())
