"""Rehearse the first dual-source binding over historical marks on a temporary ledger."""

import hashlib
import sqlite3
import subprocess
from contextlib import closing
from pathlib import Path

from fixture import BIN
from test_dual_reference import SOURCE, EmptyReferences

ROOT = Path(__file__).resolve().parent.parent
SYMBOLS = ("BTC", "ETH", "BNB", "SOL")
START = 1600000000123


def archive_hash(s, boundary, cutover, data):
    digest = hashlib.sha256(b"legacy-perp-marks/1" + s.encode())
    for n in (boundary, cutover):
        digest.update(n.to_bytes(8, "big"))
    for time, price in data:
        digest.update(time.to_bytes(8, "big"))
        digest.update(price.to_bytes(8, "big"))
    return digest.hexdigest()


def check_corrupt_copy(f, trigger, change, expected):
    shadow = f.path / (trigger + ".sqlite3")
    with (
        closing(sqlite3.connect(f.db)) as original,
        closing(sqlite3.connect(shadow)) as db,
        db,
    ):
        original.backup(db)
        clause = db.execute(
            "SELECT sql FROM sqlite_schema WHERE name=? AND type='trigger'", (trigger,)
        ).fetchone()[0]
        try:
            db.execute(change)
        except sqlite3.IntegrityError:
            db.rollback()
        else:
            raise AssertionError("missing protection for " + trigger)
        db.execute("DROP TRIGGER " + trigger)
        assert db.execute(change).rowcount == 1
        db.execute(clause)
    failure = subprocess.run(
        [BIN, "audit-funding"],
        env=dict(f.env, EXCHANGE_DB=str(shadow)),
        timeout=20,
        capture_output=True,
        text=True,
    )
    assert failure.returncode and expected in failure.stderr, failure.stderr


def run():
    with EmptyReferences() as f:
        admin = f.api("/login", data=f.staff["平台管理员"])["token"]
        f.stop()
        # The legacy rows only exist in this isolated pre-migration fixture.
        data = {
            s: [(START + 10 * i, 10**8 + 3 * i + j) for i in range(j + 1)]
            for j, s in enumerate(SYMBOLS)
        }
        with closing(sqlite3.connect(f.db)) as db, db:
            db.execute("DROP TRIGGER reference_perp_accept")
            db.execute("DELETE FROM reference_cutovers")
            for s, values in data.items():
                db.executemany(
                    "INSERT INTO mark_samples(symbol, observed_ms, price) VALUES(?,?,?)",
                    [(s, t, p) for t, p in values],
                )
            db.executescript((ROOT / "market_references.sql").read_text())
            times = {
                s: (until, at)
                for s, until, at in db.execute(
                    "SELECT symbol,legacy_ms,switched_ms FROM reference_cutovers"
                )
            }
        f.env["EXCHANGE_PERP_REFERENCE"] = "dual-v1"
        f.start()
        status = f.api("/staff/perp-reference", admin)
        assert status["state"] == "bound" and status["source"] == SOURCE
        evidence = status["activation"]
        assert [row["symbol"] for row in evidence["legacy"]] == list(SYMBOLS)
        for item in evidence["legacy"]:
            s = item["symbol"]
            until, at = times[s]
            assert (item["rows"], item["throughMs"], item["cutoverMs"]) == (
                len(data[s]),
                until,
                at,
            )
            assert until == data[s][-1][0] and item["sha256"] == archive_hash(
                s, until, at, data[s]
            )
        f.stop()
        f.env.pop("EXCHANGE_PERP_REFERENCE")
        f.start()
        assert f.api("/staff/perp-reference", admin)["activation"] == evidence
        f.stop()
        f.cli("audit-funding")
        check_corrupt_copy(
            f,
            "dual_lock_policy",
            "UPDATE dual_policy SET activation=json_set(activation,'$.payload.quotes[0].mark','1')",
            "首次绑定凭证校验失败",
        )
        check_corrupt_copy(
            f,
            "reference_activation_mark_update",
            f"UPDATE mark_samples SET price=price+1 WHERE symbol='BTC' AND observed_ms={START}",
            "旧标记或原始报价不一致",
        )
        f.cli("audit-funding")
        print(
            "Independently reproduced the old price digests, retained them on restart and rejected both altered copies."
        )


if __name__ == "__main__":
    run()
