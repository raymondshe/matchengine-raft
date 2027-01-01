"""Admin-only source review, live writer exclusion and historical cutover boundaries."""

import sqlite3
import subprocess
from contextlib import closing
from pathlib import Path

from fixture import BIN, Instance
from test_dual_reference import SOURCE, EmptyReferences
from test_platform import PlatformCase

STATUS = "/staff/perp-reference"
ROOT = Path(__file__).resolve().parent.parent


class SourceReview(PlatformCase):
    setUpClass = classmethod(lambda cls: None)

    def setUp(self):
        self.f = EmptyReferences().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.admin = self.f.api("/login", data=self.f.staff["平台管理员"])["token"]
        self.agent = self.f.api("/login", data=self.f.staff["客服坐席"])["token"]
        self.customer, _, _ = self.user("price-review")

    def status(self):
        return self.f.api(STATUS, self.admin)

    def test_no_web_binding_or_arbitrary_targets(self):
        for actor, code in (("", 401), (self.customer, 403), (self.agent, 403)):
            self.f.api(STATUS, actor, want=code)
            self.f.api(STATUS + "/check", actor, {"target": SOURCE}, want=code)
        for data in (
            {},
            {"target": "not-a-provider"},
            {"target": SOURCE, "activate": True},
            {"target": SOURCE, "url": "not-accepted"},
        ):
            self.f.api(STATUS + "/check", self.admin, data, want=422)
        r = self.status()
        self.assertEqual(
            (r["source"], r["state"], r["boundMs"], r["activation"], r["blockers"]),
            ("usd-m-premium-index", "eligible", None, None, []),
        )
        self.assertEqual(
            [x["symbol"] for x in r["legacy"]], ["BTC", "ETH", "BNB", "SOL"]
        )
        self.assertEqual(sum(x["rows"] for x in r["legacy"]), 0)
        self.assertNotIn("preflight", r)
        self.assertEqual(len(r["current"]), 4)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(
                db.execute(
                    "SELECT count(*) FROM sqlite_schema WHERE name='dual_policy'"
                ).fetchone(),
                (0,),
            )

    def test_selection_requires_exclusive_writer_on_current_format(self):
        p = subprocess.run(
            [BIN, "serve"],
            env={
                **self.f.env,
                "EXCHANGE_BIND": "127.0.0.1:0",
                "EXCHANGE_PERP_REFERENCE": "dual-v1",
            },
            capture_output=True,
            timeout=15,
        )
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("独占账本", p.stderr.decode())
        self.assertEqual(self.status()["state"], "eligible")
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(
                db.execute(
                    "SELECT count(*) FROM sqlite_schema WHERE name GLOB 'dual_*'"
                ).fetchone(),
                (0,),
            )

    def test_legacy_marks_are_not_contemporary_quotes(self):
        f = self.f
        self.assertEqual(self.status()["state"], "eligible")
        # Build a pre-cutover mark in the stopped disposable fixture, then let
        # the actual migration establish the cutover and insert rules.
        f.stop()
        with closing(sqlite3.connect(f.db)) as db, db:
            db.execute("DROP TRIGGER reference_perp_accept")
            db.execute("DELETE FROM reference_cutovers WHERE symbol='BNB'")
            db.execute("INSERT INTO mark_samples VALUES('BNB',1600000000123,100000000)")
            db.executescript((ROOT / "market_references.sql").read_text())
        f.start()
        r = self.status()
        self.assertEqual(
            (r["state"], r["legacy"][2]["rows"], r["legacy"][2]["throughMs"]),
            ("eligible", 1, 1600000000123),
        )
        with closing(sqlite3.connect(f.db)) as db, db:
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute(
                    "INSERT INTO mark_samples VALUES('BNB',1600000000124,99000000)"
                )
            db.execute(
                "INSERT INTO perp_reference_quotes VALUES('BNB',1600000000124,99000000,99000000,1600000000125)"
            )
            db.execute("INSERT INTO mark_samples VALUES('BNB',1600000000124,99000000)")
        r = self.status()
        self.assertEqual(r["state"], "blocked")
        self.assertEqual(set(r["blockers"]), {"quotes", "unpairedMarks"})
        self.assertEqual(r["legacy"][2]["rows"], 1)

    def test_old_dual_policy_is_not_backfilled(self):
        f = self.f
        f.stop()
        with closing(sqlite3.connect(f.db)) as db, db:
            db.executescript((ROOT / "dual_reference.sql").read_text())
            db.execute(
                "INSERT INTO dual_policy VALUES (1,?,'platform',1600000000000)",
                (SOURCE,),
            )
        f.start()
        r = self.status()
        self.assertEqual(
            (r["state"], r["source"], r["boundMs"], r["activation"]),
            ("bound", SOURCE, 1600000000000, None),
        )
        f.cli("audit-funding")

    def test_default_existing_quotes_distinct_from_locked_policy(self):
        with Instance() as f:
            admin = f.api("/login", data=f.staff["平台管理员"])["token"]
            self.wait_for(lambda: "quotes" in f.api(STATUS, admin)["blockers"])
            page = f.api(STATUS, admin)
            self.assertEqual(
                (page["state"], page["source"]), ("blocked", "usd-m-premium-index")
            )
            self.assertFalse(page.get("activation"))
