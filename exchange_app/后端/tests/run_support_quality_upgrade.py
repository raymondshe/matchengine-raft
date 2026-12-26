"""Rate a prior closed case, then restore active and completed callbacks with signed custody transfer."""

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
    from test_support_quality import ServiceQuality

    case = ServiceQuality()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f = case.f
            case.credit(case.a, 200)
            transfer = case.move(case.a, "spot", 11)["id"]
            t, seq = case.ticket({"type": "transfer", "id": transfer})
            old = case.read(t)
            other, reply = case.ticket()
            wallets = case.me(case.a)["wallets"]
            with closing(sqlite3.connect(f.db)) as db:
                assert db.execute(
                    "select count(*) from sqlite_schema where name='support_ratings'"
                ).fetchone() == (0,)
            f.stop()
        f.cli("audit-support")
        f.start()
        new = case.read(t)
        assert new.pop("serviceQuality")["status"] == "eligible" and old == new
        nonce = uuid.uuid4().hex
        rating = case.rate(t, seq, nonce=nonce)
        case.rate(other, reply)
        first = case.contact(t)["room"]
        final = case.finish(t, first, case.read(first)["messages"][0]["cursor"])
        key = uuid.uuid4().hex
        second = case.contact(other, nonce=key)
        summary = case.desk()
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert case.desk() == summary
        assert case.read(t)["caseReceipt"] == old["caseReceipt"]
        assert case.rate(t, seq, nonce=nonce) == rating
        assert case.contact(other, nonce=key) == second
        assert case.read(first)["serviceQuality"]["closedMs"] == final["atMs"]
        room = second["room"]
        case.finish(other, room, case.read(room)["messages"][0]["cursor"], "withdrawn")
        assert case.me(case.a)["wallets"] == wallets
        f.cli("audit-support")
        f.cli("audit-wallets")
        print(
            "Old ticket, receipt, rating, signed recovery of open and confirmed callbacks, replay and wallets verified."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
