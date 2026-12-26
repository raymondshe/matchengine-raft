"""Passive position protection across real book matches, restarts and exact quantity partitions."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import sqlite3
import time
from threading import Barrier
import uuid

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command


class Coverage(ExpressCase):
    def setUp(self):
        super().setUp()
        self.long = self.trader("holder")
        self.short = self.trader("short")
        self.other = self.trader("counter")
        self.origin = self.open(self.long, self.short)

    def trader(self, label):
        token, _, _ = self.user(label)
        self.credit(token, "500")
        self.move(token, "futures", 500)
        return token

    def place(self, t, side, size, price, **kw):
        return self.order(
            t, side, size, price, sym="SOL", venue="perp", leverage=5, **kw
        )

    def open(self, long, short, q="1", price="100"):
        self.place(long, "buy", q, price)
        self.assertEqual(self.place(short, "sell", q, price)["state"], "filled")
        return self.f.api("/positions/risk?symbol=SOLUSDT", long)["selected"]["id"]

    def protect(self, t=None, cid=None, *, size=None, want=200, **override):
        base = dict(
            symbol="SOL",
            contract=cid or self.origin,
            workingType="mark",
            sizeMode="fixed" if size else "all",
            followPosition=True,
            stopLoss={"trigger": "95", "execution": "market"},
        )
        if size:
            base["quantity"] = size
        return self.f.cmd(
            t or self.long, "position_exit", want=want, **{**base, **override}
        )

    def passive(
        self,
        new=None,
        size="1",
        price="101",
        origin=None,
        holder=None,
        flip=False,
        nonce=None,
        want=200,
    ):
        dest = self.place(new or self.other, "buy" if flip else "sell", size, price)
        self.assertEqual(dest["state"], "open")
        return self.place(
            holder or self.short,
            "sell" if flip else "buy",
            size,
            price,
            intent="close",
            contract=origin or self.origin,
            nonce=nonce,
            want=want,
        )

    def family(self, id, t=None, more="", want=200):
        return self.f.api(
            "/positions/exits?strategy=all&family=" + id + more,
            t or self.long,
            want=want,
        )

    def mark(self, px):
        self.f.prices["SOL"] = px
        self.wait_for(
            lambda: self.f.api("/market?venue=perp&symbol=SOL")["mark"]["price"]
            == str(px)
        )

    def audit(self):
        r = self.f.api("/staff/positions/exit-coverage/audit", self.admin)
        self.assertEqual(r["mismatches"], 0, r)
        return r

    def test_full_handoff_preserves_stop_and_fee_revision_and_executes_real_close_after_restart(
        self,
    ):
        self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=0,
            takerPpm=1000,
            expected="0",
        )
        root = self.protect()["id"]
        self.passive()
        rows = self.family(root)["items"]
        child, old = rows
        self.assertEqual(
            (
                old["state"],
                old["coverage"]["delegated"],
                child["coverage"]["parent"],
                child["coverage"]["cap"],
            ),
            ("expired", "1", root, "1"),
        )
        self.assertEqual(
            (child["state"], child["stopLoss"], child["workingType"]),
            ("armed", old["stopLoss"], "mark"),
        )
        self.assertNotEqual(child["contract"], self.origin)
        detail = "/positions/exits?strategy=all&id=" + child["id"]
        self.assertEqual(self.f.api(detail, self.long)["items"], [child])
        self.assertEqual(self.f.api(detail, self.other)["items"], [])
        self.f.api(detail, want=401)
        self.assertEqual(
            self.f.api("/positions/risk?symbol=SOLUSDT", self.long)["exitPlan"]["id"],
            child["id"],
        )
        self.family(root, self.short, want=422)
        self.f.api(
            "/positions/exits?scope=platform&family=" + root, self.support, want=403
        )
        self.f.api("/staff/positions/exit-coverage/audit", self.long, want=403)
        self.assertEqual(
            self.family(root, self.admin, "&scope=platform")["items"], rows
        )
        self.f.stop()
        self.f.start()
        revision = self.f.api("/market?venue=perp&symbol=SOL")["rules"]["feeSchedule"][
            "revision"
        ]
        self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=0,
            takerPpm=2000,
            expected=revision,
        )
        buyer = self.trader("funded-bid")
        self.place(buyer, "buy", "1", "95")
        self.mark(95)
        self.wait_for(lambda: self.family(root)["items"][0]["state"] == "triggered")
        triggered = self.family(root)["items"][0]
        self.assertEqual(
            (triggered["leg"], triggered["order"]["filled"]), ("stopLoss", "1")
        )
        receipt = self.f.api(
            "/orders/receipt?order=" + triggered["order"]["id"], self.long
        )["detail"]["closeSettlement"]
        self.assertEqual((receipt["quantity"], receipt["fee"]), ("1", "0.095"))
        self.assertEqual(self.audit()["transfers"], 1)
        self.f.cli("audit-exit-coverage")
        self.f.cli("audit-perp-closes")

    def test_fixed_authorization_prioritizes_original_remainder_and_keeps_total_capped(
        self,
    ):
        root = self.protect(size=".7")["id"]
        self.passive(size=".2")
        self.assertEqual(len(self.family(root)["items"]), 1)
        self.passive(size=".4")
        child, old = self.family(root)["items"]
        self.assertEqual(
            (
                child["quantity"],
                child["coverage"]["moved"],
                child["coverage"]["sourceSize"],
                old["coverage"]["cap"],
            ),
            ("0.3", "0.4", "0.8", "0.4"),
        )
        # The same child can move again. A passive reassignment never increases the root's cap.
        self.passive(
            new=self.trader("next-short"),
            size=".4",
            origin=child["contract"],
            holder=self.other,
        )
        self.passive(size=".4")
        rows = self.family(root)["items"]
        self.assertEqual(len(rows), 4)
        self.assertEqual(
            sum(Decimal(p["coverage"]["cap"]) for p in rows if p["state"] == "armed"),
            Decimal(".7"),
        )
        pg = self.family(root, more="&limit=1")
        self.assertEqual(
            self.family(root, more="&limit=1&before=" + pg["next"])["items"][0]["id"],
            rows[1]["id"],
        )
        self.place(self.trader("two-stops-bid"), "buy", ".7", "95")
        self.mark(95)
        self.wait_for(
            lambda: all(x["state"] != "armed" for x in self.family(root)["items"])
        )
        self.assertEqual(
            sum(
                Decimal(x["order"]["filled"])
                for x in self.family(root)["items"]
                if x["order"]
            ),
            Decimal(".7"),
        )
        self.assertEqual(self.audit()["active"], 0)

    def test_replacement_is_lot_scoped_and_cancel_family_is_private_and_idempotent(
        self,
    ):
        root = self.protect()["id"]
        self.passive(size=".3")
        self.protect(replace=root, expectedDelegated="0", want=422)
        self.protect(replace=root, want=422)
        replacement = self.protect(replace=root, expectedDelegated="0.3")["id"]
        n = uuid.uuid4().hex
        op = {"kind": "cancel_position_exit", "id": root, "scope": "family"}
        self.f.api("/command", self.short, op, n, want=422)
        with second_service(self.f) as peer:
            with ThreadPoolExecutor(8) as pool:
                items = list(
                    pool.map(
                        lambda i: (self.f if i % 2 else peer).api(
                            "/command", self.long, op, n
                        ),
                        range(8),
                    )
                )
        self.assertTrue(all(row == items[0] for row in items))
        self.assertEqual(items[0]["cancelled"], 1)
        self.assertEqual(
            self.f.api("/positions/exits/receipt", self.long, op, n)["item"], items[0]
        )
        self.assertEqual(self.family(replacement)["items"][0]["state"], "armed")
        self.assertEqual(self.audit()["active"], 1)
        self.f.cmd(
            self.long, "cancel_position_exit", id=replacement, scope="other", want=422
        )

    def test_trailing_peak_and_activation_timestamp_carry_to_each_successor(self):
        root = self.protect(
            strategy="trailing", callbackRate="5", activationPrice="105", stopLoss=None
        )["id"]
        self.passive(size=".2")
        self.assertTrue(
            all(
                p["trailing"]["activatedMs"] is None for p in self.family(root)["items"]
            )
        )
        self.mark(110)
        self.wait_for(
            lambda: all(
                p["trailing"]["extreme"] == "110" for p in self.family(root)["items"]
            )
        )
        self.passive(size=".8", price="109")
        rows = self.family(root)["items"]
        self.assertEqual(rows[0]["coverage"]["inheritedExtreme"], "110")
        self.assertEqual(len({p["trailing"]["activatedMs"] for p in rows}), 1)
        self.assertEqual({p["trailing"]["stopPrice"] for p in rows}, {"104.5"})
        self.f.stop()
        self.f.start()
        self.place(self.trader("trail-buyer"), "buy", "1", "104.5")
        self.mark(104)
        self.wait_for(
            lambda: all(p["state"] != "armed" for p in self.family(root)["items"])
        )
        self.assertEqual(
            sum(
                Decimal(p["order"]["filled"])
                for p in self.family(root)["items"]
                if p["order"]
            ),
            1,
        )
        self.audit()

    def test_old_scope_owner_close_and_same_holder_netting_do_not_create_new_instructions(
        self,
    ):
        self.protect(followPosition=False)
        self.passive(size="1")
        reports = self.f.api("/positions/exits?strategy=all", self.long)["items"]
        self.assertEqual(
            (len(reports), reports[0]["coverage"], reports[0]["state"]),
            (1, None, "expired"),
        )
        first = self.f.api("/positions/risk?symbol=SOLUSDT", self.long)["selected"][
            "id"
        ]
        root = self.protect(cid=first)["id"]
        another = self.trader("other-long")
        other_lot = self.open(another, self.long)
        opposite = self.protect(
            t=self.long,
            cid=other_lot,
            stopLoss={"trigger": "105", "execution": "market"},
        )["id"]
        self.place(another, "sell", "1", "100", intent="close", contract=other_lot)
        self.place(self.other, "buy", "1", "100", intent="close", contract=first)
        for plan in (root, opposite):
            row = self.family(plan)["items"]
            self.assertEqual(
                (len(row), row[0]["state"], row[0]["coverage"]["delegated"]),
                (1, "expired", "0"),
            )
        self.assertEqual(self.audit()["transfers"], 0)

    def test_interrupted_carry_rolls_back_the_entire_fill_and_encrypted_restore_matches(
        self,
    ):
        root = self.protect()["id"]
        self.place(self.other, "sell", "1", "101")

        def snapshot(db):
            return [
                db.execute("SELECT * FROM " + t + " ORDER BY rowid").fetchall()
                for t in (
                    "contracts",
                    "orders",
                    "fills",
                    "wallets",
                    "movements",
                    "exit_plans",
                    "exit_coverage",
                )
            ]

        with closing(sqlite3.connect(self.f.db)) as db, db:
            before = snapshot(db)
            db.execute(
                "CREATE TRIGGER interrupted BEFORE INSERT ON exit_coverage WHEN NEW.parent IS NOT NULL BEGIN SELECT RAISE(ABORT,'interrupted private fixture');END"
            )
        n = uuid.uuid4().hex
        args = dict(intent="close", contract=self.origin, nonce=n)
        self.place(self.short, "buy", "1", "101", want=500, **args)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            self.assertEqual(snapshot(db), before)
            db.execute("DROP TRIGGER interrupted")
        self.assertEqual(
            self.place(self.short, "buy", "1", "101", **args),
            self.place(self.short, "buy", "1", "101", **args),
        )
        child = self.family(root)["items"][0]
        key = self.f.path / "coverage.agekey"
        recipient = command(self.f, "ledger-recovery-key", key)["recipient"]
        pin = command(self.f, "ledger-backup-authority")["authority"]
        archive, restore = self.f.path / "archive", self.f.path / "review"
        command(self.f, "backup-ledger", recipient, archive)
        self.assertEqual(
            command(self.f, "restore-ledger", archive, pin, key, restore)["mismatches"],
            0,
        )
        self.assertEqual(
            command(self.f, "audit-exit-coverage", db=restore / "exchange.sqlite3"),
            self.audit(),
        )
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("UPDATE exit_coverage SET delegated=0 WHERE plan=?", (root,))
        broken = self.f.api("/staff/positions/exit-coverage/audit", self.admin)
        self.assertGreater(broken["mismatches"], 0)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE exit_coverage SET delegated=granted WHERE plan=?", (root,)
            )
        self.assertNotEqual(child["id"], root)
        self.audit()

    def test_successor_crossed_during_other_trigger_executes_on_the_same_mark_sample(
        self,
    ):
        early, peer, bid = [
            self.trader(label) for label in ("first-seller", "first-peer", "next-buyer")
        ]
        first = self.open(early, peer)
        limit = {
            "trigger": "105",
            "execution": "limit",
            "price": "104",
            "timeInForce": "IOC",
        }
        self.protect(t=early, cid=first, stopLoss=None, takeProfit=limit)
        root = self.protect(stopLoss=None, takeProfit=limit)["id"]
        self.place(self.short, "buy", "1", "105", intent="close", contract=self.origin)
        self.place(bid, "buy", "1", "104")
        # Pin the provider sample. A subsequent tick must not be needed to catch the successor.
        sample = int(time.time() * 1000)
        self.f.mark_times["SOL"] = sample
        self.mark(105)
        self.wait_for(lambda: any(p["order"] for p in self.family(root)["items"]))
        new, old = self.family(root)["items"]
        self.assertEqual(
            (
                old["state"],
                new["coverage"]["parent"],
                new["observedMs"],
                new["order"]["filled"],
            ),
            ("expired", root, sample, "1"),
        )
        self.assertEqual(
            self.f.api("/positions/exits", early)["items"][0]["observedMs"], sample
        )
        self.assertEqual(self.audit()["active"], 0)

    def test_concurrent_family_revocation_and_fill_then_freeze_cover_all_descendants(
        self,
    ):
        root = self.protect()["id"]
        trail = self.protect(strategy="trailing", callbackRate="5", stopLoss=None)["id"]
        self.passive(size=".25")
        self.place(self.other, "sell", ".75", "101")
        barrier = Barrier(2)
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:

            def revoke():
                barrier.wait()
                return peer.cmd(
                    self.long, "cancel_position_exit", id=root, scope="family"
                )

            future = pool.submit(revoke)
            barrier.wait()
            self.place(
                self.short, "buy", ".75", "101", intent="close", contract=self.origin
            )
            self.assertIn(future.result()["cancelled"], (2, 3))
        self.assertFalse(any(p["state"] == "armed" for p in self.family(root)["items"]))
        self.assertEqual(
            sum(p["state"] == "armed" for p in self.family(trail)["items"]), 2
        )
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.me(self.long)["user"]["id"],
            field="frozen",
            value=True,
            reason="核对暂停交易",
        )
        self.assertFalse(
            any(p["state"] == "armed" for p in self.family(trail)["items"])
        )
        self.assertEqual(self.audit()["active"], 0)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.me(self.long)["user"]["id"],
            field="frozen",
            value=False,
            reason="复核结束",
        )
        self.assertFalse(
            any(p["state"] == "armed" for p in self.family(trail)["items"])
        )

    def test_audit_requires_the_actual_matched_counterparty_and_retains_missing_authority_evidence(
        self,
    ):
        self.protect(followPosition="true", want=422)
        root = self.protect()["id"]
        self.passive()
        child = self.family(root)["items"][0]
        unrelated = self.trader("unrelated-short")
        self.open(self.long, unrelated, price="101")
        clone = self.f.path / "independent.sqlite3"
        with (
            closing(sqlite3.connect(self.f.db)) as primary,
            closing(sqlite3.connect(clone)) as db,
        ):
            primary.backup(db)
            uid = self.me(unrelated)["user"]["id"]
            wrong = db.execute(
                "SELECT id FROM contracts WHERE seller=? AND state='open'", (uid,)
            ).fetchone()[0]
            self.assertNotEqual(wrong, child["contract"])
            db.execute(
                "UPDATE exit_plans SET contract_id=? WHERE id=?", (wrong, child["id"])
            )
            db.commit()
        command(self.f, "audit-exit-coverage", db=clone, ok=False)
        with closing(sqlite3.connect(clone)) as db, db:
            db.execute("DROP TABLE exit_coverage")
        command(self.f, "audit-exit-coverage", db=clone, ok=False)
        error = command(self.f, "init-staff", db=clone, ok=False)
        self.assertIn("缺少原有换手保护授权", error)
        self.assertEqual(self.audit()["mismatches"], 0)
