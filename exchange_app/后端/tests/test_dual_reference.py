"""Offline provenance, migration and restart invariants, with no external price injection path."""

import json
import sqlite3
import subprocess
import time
import unittest
from contextlib import closing
from pathlib import Path

from fixture import BIN, Instance

ROOT = Path(__file__).resolve().parent.parent
SOURCE = "bitget-mexc-usdt-v1"


class EmptyReferences(Instance):
    def start(self):
        self.perp_reference_reply = lambda: (451, {"error": "not available"})
        return super().start()


class PriceBoundary(unittest.TestCase):
    def setUp(self):
        self.f = EmptyReferences().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.f.api("/market/references?symbol=BTC", want=422)
        self.f.stop()
        self.at = int(time.time() * 1000) - 800

    def cli(self, *args, **env):
        result = subprocess.run(
            [str(BIN), *args],
            env={**self.f.env, **env},
            timeout=17,
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        return result

    def insert(self, db):
        t = self.at
        a = 100 * 10**8
        db.execute("PRAGMA foreign_keys=ON")
        self.assertEqual(
            db.execute("select count(*) from perp_reference_quotes").fetchone(), (0,)
        )
        db.executescript((ROOT / "dual_reference.sql").read_text())
        db.execute("INSERT INTO dual_policy VALUES(1,?,'platform',?)", (SOURCE, t - 2))
        db.execute(
            "INSERT INTO dual_quotes VALUES('SOL',?,?,?,?,?,?,?,?,?,?)",
            (t, t + 1, t, "100", "100", t - 1, "100", "100", a, a),
        )
        db.execute(
            "INSERT INTO perp_reference_quotes VALUES('SOL',?,?,?,?)", (t, a, a, t + 1)
        )
        db.execute("INSERT INTO mark_samples VALUES('SOL',?,?)", (t, a))

    def test_default_history_cannot_be_relabeled_or_combined_with_sandbox(self):
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "INSERT INTO perp_reference_quotes VALUES('BTC',?,1,1,?)",
                (self.at, self.at + 1),
            )
        self.assertIn(
            "不能切换", self.cli("serve", EXCHANGE_PERP_REFERENCE="dual-v1").stderr
        )
        self.assertIn(
            "混用",
            self.cli(
                "serve",
                EXCHANGE_PERP_REFERENCE="dual-v1",
                EXCHANGE_SANDBOX_PERP_PROVIDER="bitget",
            ).stderr,
        )
        self.assertIn(
            "不支持", self.cli("serve", EXCHANGE_PERP_REFERENCE="guess").stderr
        )
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(
                db.execute(
                    "SELECT COUNT(*) FROM sqlite_schema WHERE name='dual_policy'"
                ).fetchone(),
                (0,),
            )

    def test_foreign_observations_cannot_cross_binding_or_reuse_cached_leg(self):
        with closing(sqlite3.connect(self.f.db)) as db, db:
            self.insert(db)
            for sql in [
                "DELETE FROM dual_policy",
                "UPDATE dual_policy SET bound_ms=1",
                "DELETE FROM dual_quotes",
                "UPDATE dual_quotes SET bg_mark='9'",
                "DELETE FROM mark_samples",
                "UPDATE mark_samples SET price=1",
                "INSERT INTO perp_reference_quotes VALUES('BNB',1800000000000,1,1,1800000000001)",
                "INSERT INTO dual_quotes SELECT symbol,observed_ms+1,received_ms+1,bg_ms+1,bg_mark,bg_index,mx_ms,mx_mark,mx_index,mark_atoms,index_atoms FROM dual_quotes",
            ]:
                with self.assertRaises(sqlite3.IntegrityError):
                    db.execute(sql)
        self.f.cli("audit-funding")
        self.assertIn(
            "混用", self.cli("serve", EXCHANGE_PERP_REFERENCE="default").stderr
        )
        self.assertIn(
            "混用", self.cli("serve", EXCHANGE_SANDBOX_PERP_PROVIDER="bitget").stderr
        )

    def test_corrupt_active_head_refuses_boot_and_audit_recomputes_unrounded_values(
        self,
    ):
        with closing(sqlite3.connect(self.f.db)) as db, db:
            self.insert(db)
            sql = db.execute(
                "select sql from sqlite_schema where name='dual_lock_quote'"
            ).fetchone()[0]
            db.execute("DROP TRIGGER dual_lock_quote")
            db.execute("UPDATE dual_quotes SET bg_index='100.000000015'")
            db.execute(sql)
        self.assertIn("最新凭证不符", self.cli("serve").stderr)
        result = self.cli("audit-funding")
        self.assertEqual(
            json.loads(result.stdout.splitlines()[-1])["referenceDifferences"], 1
        )

    def test_missing_binding_guards_refuse_audit_and_restart(self):
        with closing(sqlite3.connect(self.f.db)) as db, db:
            self.insert(db)
            db.execute("DROP TRIGGER dual_require")
        self.assertIn("保护规则缺失", self.cli("audit-funding").stderr)
        self.assertIn("保护规则缺失", self.cli("serve").stderr)

    def test_missing_policy_row_never_silently_reverts(self):
        with closing(sqlite3.connect(self.f.db)) as db, db:
            self.insert(db)
            sql = db.execute(
                "select sql from sqlite_schema where name='dual_keep_policy'"
            ).fetchone()[0]
            db.execute("DROP TRIGGER dual_keep_policy")
            db.execute("DELETE FROM dual_policy")
            db.execute(sql)
        self.assertIn("来源不一致", self.cli("serve").stderr)
