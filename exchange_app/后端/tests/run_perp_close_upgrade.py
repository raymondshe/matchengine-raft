"""Restore a signed pre-receipt ledger and upgrade an open, partially filled close in place."""

from argparse import ArgumentParser
from contextlib import closing
from pathlib import Path
import json
import sqlite3
import subprocess

import fixture
from test_perp_close_receipts import PerpCloses


def main(previous):
    current = fixture.BIN
    fixture.BIN = previous
    case = PerpCloses()
    try:
        case.setUp()
        f = case.f
        close = case.close(case.long, "sell", "1", 102)["id"]
        case.post(case.book, "buy", ".4", 102)
        ticket = f.cmd(
            case.long,
            "ticket",
            receipt={"type": "order", "id": close},
            body="核对升级前的首笔成交",
        )["id"]
        old = case.receipt(case.long, close)
        assert (
            "settlement" not in old["items"][0]
            and "closeSettlement" not in old["detail"]
        )

        def run(binary, *args, db=None):
            env = f.env if db is None else {**f.env, "EXCHANGE_DB": str(db)}
            p = subprocess.run(
                [binary, *map(str, args)],
                env=env,
                capture_output=True,
                text=True,
                timeout=70,
            )
            assert p.returncode == 0, (args[0], p.stderr[-200:])
            return json.loads(p.stdout.splitlines()[-1])

        key = f.path / "recovery.agekey"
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
        assert restored["state"] == "review" and restored["mismatches"] == 0
        old_copy = f.path / "old-review/exchange.sqlite3"
        assert run(current, "audit-perp-closes", db=old_copy)["historical"]
        f.stop()
        fixture.BIN = current
        f.start()
        d = case.receipt(case.long, close)
        assert (
            d["detail"]["closeSettlement"]["unlinked"] == "0.4"
            and d["items"] == old["items"]
        )
        case.post(case.book, "buy", ".6", 102)
        d = case.receipt(case.long, close)
        assert (
            d["detail"]["filled"] == "1"
            and d["detail"]["closeSettlement"]["complete"] is False
        )
        assert (
            d["detail"]["closeSettlement"]["quantity"] == "0.6"
            and d["detail"]["closeSettlement"]["walletChange"] == "7.2"
        )
        assert d["items"][1:] == old["items"]
        card = f.api("/tickets/" + ticket + "/messages", case.long)["caseReceipt"]
        assert (
            "closeSettlement" not in card["initial"]
            and card["current"]["closeSettlement"] == d["detail"]["closeSettlement"]
        )
        run(current, "backup-ledger", recipient, f.path / "after")
        latest = run(
            current,
            "restore-ledger",
            f.path / "after",
            authority,
            key,
            f.path / "new-review",
        )
        assert latest["mismatches"] == 0 and latest["state"] == "review"
        new_copy = f.path / "new-review/exchange.sqlite3"
        report = run(current, "audit-perp-closes", db=new_copy)
        assert (
            report["mismatches"] == 0
            and report["receipts"] == 1
            and report["afterFill"] == old["items"][0]["seq"]
        )
        with closing(sqlite3.connect(new_copy.as_uri() + "?mode=ro", uri=True)) as db:
            for table in ("perp_close_receipts", "perp_close_epoch"):
                assert db.execute(
                    "SELECT count(*) FROM sqlite_schema WHERE tbl_name=? AND name GLOB 'ledger_write_guard_*'",
                    (table,),
                ).fetchone() == (3,)
        f.stop()
        f.start()
        assert case.receipt(case.long, close)["items"] == d["items"]
        assert case.audit_close() == 1
        case.tearDown()
        print(
            json.dumps(
                dict(
                    legacyFill="0.4",
                    linkedFill="0.6",
                    unchangedLegacyReceipts=1,
                    restoredSignedArchives=2,
                    mismatches=0,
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
