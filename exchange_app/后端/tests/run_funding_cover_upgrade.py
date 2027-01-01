"""Check an older order case, one-off funding cover, ledger integrity and signed restore."""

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
    from test_funding_cover import BASE, FundingCover, confirm, settle_fixture
    from test_ledger_recovery import command

    case = FundingCover()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f, t = case.f, case.a
            with closing(sqlite3.connect(f.db)) as db:
                order = db.execute(
                    "SELECT id FROM orders WHERE uid=? LIMIT 1", (case.uid,)
                ).fetchone()[0]
                assert db.execute(
                    "SELECT count(*) FROM sqlite_schema WHERE name='funding_covers'"
                ).fetchone() == (0,)
            old = f.cmd(
                t,
                "ticket",
                receipt={"type": "order", "id": order},
                body="这笔成交的详情",
            )["id"]
            path = "/tickets/" + old + "/messages"
            proof = f.api(path, t)["caseReceipt"]
            wallets = case.me(t)["wallets"]
            f.stop()
        f.start()
        assert case.me(t)["wallets"] == wallets and case.history() == []
        assert f.api(path, t)["caseReceipt"] == proof
        q = case.preview()
        key = uuid.uuid4().hex
        grant = f.api("/command", t, confirm(q), key)
        ticket = f.cmd(
            t,
            "ticket",
            receipt={"type": "funding_cover", "id": grant["cover"]},
            body="已授权，请核对",
        )["id"]
        f.cmd(case.support, "claim_ticket", id=ticket)
        settle_fixture(f, grant["endsMs"])
        row = case.history()[0]
        assert row["state"] == "covered" and row["amount"] == "0.06"
        secure = keys(f)
        f.stop()
        broken = f.path / "mismatch.sqlite3"
        with (
            closing(sqlite3.connect(f.db)) as source,
            closing(sqlite3.connect(broken)) as copy,
            copy,
        ):
            source.backup(copy)
            try:
                copy.execute("UPDATE funding_cover_results SET expected='1'")
            except sqlite3.IntegrityError as ex:
                assert "fixed funding decision" in str(ex)
            else:
                raise AssertionError("writable receipt")
            copy.execute("DROP TRIGGER fc_result_fixed")
            copy.execute("UPDATE funding_cover_results SET expected='1'")
        assert "差异" in command(f, "audit-wallets", db=broken, ok=False)
        handoff(f, *secure)
        assert f.api("/command", t, confirm(q), key) == grant
        assert f.api(BASE + "/resolve", t, confirm(q), key)["item"] == grant
        assert case.history() == [row]
        current = f.api("/tickets/" + ticket + "/messages", case.support)["caseReceipt"]
        assert (
            current["initial"]["state"] == "armed"
            and current["current"]["state"] == "covered"
        )
        assert f.api(path, t)["caseReceipt"] == proof
        case.audit(1, 1)
        print(
            "Upgrade, immutable receipts, corrupted copy detection, signed restore, support snapshot and replay verified."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
