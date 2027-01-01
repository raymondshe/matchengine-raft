"""Signed portfolio exits on isolated accounts, including real book trades and replay."""

import copy
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from urllib.parse import urlencode

import test_close_all as ca
from fixture import perp_sample
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command

ROOT = "/positions/pnl-targets"


class Targets(ExpressCase):
    sandbox = True
    setUp = ca.CloseAll.setUp
    account = ca.CloseAll.account
    limit = ca.CloseAll.limit
    lot = ca.CloseAll.lot
    quote = ca.CloseAll.quote
    start = ca.CloseAll.start
    detail = ca.CloseAll.detail
    finish = ca.CloseAll.finish
    sql = ca.CloseAll.sql

    def read(self, token=None, want=200, **opts):
        return self.f.api(ROOT + "?" + urlencode(opts), token or self.owner, want=want)

    def item(self, k):
        return self.read(id=k)["items"][0]

    def plan(self, token=None, want=200, **opts):
        result = self.f.api(
            ROOT + "/preview",
            token or self.owner,
            {"profit": "3", "loss": "2", "days": 7, "source": "mark", **opts},
            want=want,
        )
        if want == 200:
            return {
                "kind": "pnl_target",
                "terms": result["terms"],
                "stamp": result["stamp"],
            }
        return result

    def arm(self, **kw):
        return self.f.api("/command", self.owner, self.plan(**kw), uuid.uuid4().hex)[
            "id"
        ]

    def cancel(self, k, want=200):
        return self.f.cmd(self.owner, "pnl_target_cancel", id=k, want=want)

    def tick(self, *pairs):
        time.sleep(0.025)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            for index, (sym, px) in enumerate(pairs, start=-len(pairs)):
                perp_sample(db, sym, int(time.time() * 1000) + index, px * 10**8)

    def result(self, k):
        self.wait_for(lambda: self.item(k)["state"] != "armed")
        r = self.item(k)
        self.assertTrue(r["batch"], r["reason"])
        detail = self.finish(r["batch"])
        return self.item(k), detail

    def verify(self, plans=1, triggers=1):
        for audit in ("audit-wallets", "audit-close-all", "audit-support"):
            self.f.cli(audit)
        r = self.f.api("/staff/ledger/audit", self.admin)
        self.assertEqual((r["pnlTargets"], r["pnlTriggered"]), (plans, triggers))

    def test_two_markets_bounce_partial_fills_releases_only_own_perp_orders(self):
        long = self.lot("buy", "SOL", "1", "100")
        self.lot("sell", "ETH", ".2", "2000")
        reduce = self.limit(
            self.owner, "SOL", "sell", ".4", 109, intent="close", contract=long
        )["id"]
        opening = self.limit(self.owner, "ETH", "buy", ".02", 1900)["id"]
        fixed = self.f.cmd(
            self.owner,
            "position_exit",
            contract=long,
            symbol="SOL",
            workingType="mark",
            sizeMode="all",
            takeProfit={"trigger": "109", "execution": "market"},
            strategy="fixed",
        )["id"]
        self.move(self.owner, "spot", 75)
        spot = self.order(self.owner, "buy", ".025", "1900", sym="ETH")["id"]
        self.limit(self.maker, "SOL", "buy", ".65", "99.5")
        self.limit(self.maker, "ETH", "sell", ".2", "2050")
        self.assertEqual(
            self.read()["status"]["pending"],
            {"orders": 2, "conditions": 1, "twap": 0, "reserve": "7.6"},
        )
        k = self.arm()
        self.tick(("ETH", 1995), ("SOL", 102), ("SOL", 100))
        r, d = self.result(k)
        self.assertEqual(
            (r["state"], r["trigger"]["total"], r["release"], r["residual"]),
            ("profit", "3", "7.6", 1),
        )
        self.assertEqual(
            [(i["symbol"], i["side"], i["pnl"]) for i in r["trigger"]["items"]],
            [("ETH", "short", "1"), ("SOL", "long", "2")],
        )
        self.assertEqual(
            [(x["filled"], x["remaining"]) for x in d["totals"]],
            [("0.2", "0"), ("0.65", "0.35")],
        )
        self.assertEqual(
            {i["id"] for i in self.detail(r["batch"], view="orders")["items"]},
            {reduce, opening},
        )
        self.assertEqual(
            self.detail(r["batch"], view="conditions")["items"][0]["id"], fixed
        )
        self.assertEqual(
            self.sql("SELECT state FROM orders WHERE id=?", (spot,)), [("open",)]
        )
        self.cancel(k, want=422)
        self.verify()

    def test_contract_loss_needs_real_last_fill_not_mark_and_closes_at_resting_price(
        self,
    ):
        self.lot("buy", "SOL", "1", 100)
        k = self.arm(source="contract", profit=None)
        self.tick(("SOL", 98))
        self.wait_for(lambda: self.read()["status"]["mark"]["total"] == "-2")
        self.assertEqual(self.item(k)["state"], "armed")
        self.limit(self.peer, "SOL", "buy", "1", 97)
        self.limit(self.peer, "SOL", "buy", ".1", 98)
        self.limit(self.maker, "SOL", "sell", ".1", 98)
        r, d = self.result(k)
        self.assertEqual(
            (r["state"], r["trigger"]["total"], d["totals"][0]["filled"]),
            ("loss", "-2", "1"),
        )
        self.assertTrue(r["trigger"]["items"][0]["fill"])
        self.assertEqual(
            self.sql("SELECT price FROM fills ORDER BY seq DESC LIMIT 1"),
            [(97 * 10**8,)],
        )
        self.verify()

    def test_empty_book_no_liquidity_and_strict_price_band_after_gap(self):
        self.lot("buy", "SOL", "1", 100)
        self.limit(self.maker, "SOL", "buy", ".5", 91)
        k = self.arm(loss=None)
        self.tick(("SOL", 109), ("SOL", 85))
        r, d = self.result(k)
        self.assertEqual(
            (
                r["trigger"]["items"][0]["bound"],
                d["totals"][0]["filled"],
                r["residual"],
            ),
            ("98.1", "0", 1),
        )
        self.verify()

    # Commands and account separation
    def test_validation_stale_session_snapshot_and_untrusted_input(self):
        f = self.f
        self.plan(want=422)
        self.lot("buy", "SOL", "1", 100)
        for params in [
            {"days": 0},
            {"days": 31},
            {"loss": "0"},
            {"loss": "-0.1"},
            {"source": "index"},
            {"profit": "0.000000001"},
            {"profit": None, "loss": None},
            {"previous": ""},
            {"extra": "invalid"},
        ]:
            self.plan(want=422, **params)
        q = self.plan()
        wrong = copy.deepcopy(q)
        wrong["terms"]["spec"]["loss"] = "0.2"
        for t, d in [
            (self.owner, wrong),
            (self.peer, q),
            (self.owner, {**q, "unused": 0}),
        ]:
            f.api("/command", t, d, uuid.uuid4().hex, want=422)
        self.limit(self.owner, "SOL", "buy", ".1", 94)
        f.api("/command", self.owner, q, uuid.uuid4().hex, want=422)
        q = self.plan()
        self.owner = f.api("/login", data=self.creds)["token"]
        f.api("/command", self.owner, q, uuid.uuid4().hex, want=422)
        self.tick(("SOL", 104))
        self.plan(want=422)
        self.assertEqual(self.read()["items"], [])
        self.verify(0, 0)

    def test_idempotent_across_two_processes_and_abandoned_request_fence(self):
        self.lot("buy", "SOL", "1", 100)
        f, a = self.f, self.owner
        q = self.plan()
        key = uuid.uuid4().hex
        with second_service(f) as peer, ThreadPoolExecutor(4) as pool:

            def post(i):
                return (f if i % 2 else peer).api("/command", a, q, key)

            rows = list(pool.map(post, range(4)))
            self.assertTrue(all(x == rows[0] for x in rows))
            self.assertEqual(f.api(ROOT + "/resolve", a, q, key)["item"], rows[0])
            d = {"kind": "pnl_target_cancel", "id": rows[0]["id"]}
            lost = uuid.uuid4().hex
            self.assertEqual(
                peer.api(ROOT + "/resolve", a, d, lost)["status"], "abandoned"
            )
            f.api("/command", a, d, lost, want=409)
            self.assertEqual(self.read()["status"]["active"], d["id"])
            self.tick(("SOL", 103), ("SOL", 104))
            self.result(d["id"])
        self.assertEqual(self.sql("SELECT count(*) FROM close_batches"), [(1,)])
        self.verify()

    def test_edit_atomic_rollback_replace_cancel_and_owner_pagination(self):
        self.lot("sell", "SOL", "1", 100)
        old = self.arm(days=1)
        self.plan(want=422)
        self.f.cmd(self.peer, "pnl_target_cancel", id=old, want=422)
        q = self.plan(previous=old, source="contract", profit=None, loss="1.1", days=90)
        self.sql(
            "CREATE TRIGGER fail_replace BEFORE INSERT ON pnl_watch BEGIN SELECT RAISE(ABORT,'no write'); END"
        )
        nonce = uuid.uuid4().hex
        self.f.api("/command", self.owner, q, nonce, want=500)
        self.assertEqual(self.item(old)["state"], "armed")
        self.sql("DROP TRIGGER fail_replace")
        new = self.f.api("/command", self.owner, q, nonce)["id"]
        self.cancel(old, want=422)
        r = self.read(limit=1)
        self.assertEqual((r["items"][0]["previous"], r["items"][0]["days"]), (old, 90))
        g = self.read(before=r["next"])["items"][0]
        self.assertEqual((g["state"], g["replacement"]), ("replaced", new))
        self.read(self.peer, before=r["next"], want=422)
        self.assertEqual(self.read(self.peer, id=new)["items"], [])
        self.assertEqual(self.read(active="true")["items"][0]["id"], new)
        self.assertEqual([r["id"] for r in self.read(active="false")["items"]], [old])
        self.cancel(new)
        self.assertEqual(self.read(active="true")["items"], [])
        self.assertEqual(self.item(new)["state"], "cancelled")
        self.assertEqual(self.sql("SELECT count(*) FROM close_batches"), [(0,)])
        self.verify(2, 0)

    def test_account_controls_and_fee_revision_stop_watch_and_prevent_resurrection(
        self,
    ):
        self.lot("buy", "SOL", "1", 100)
        for field in ("frozen", "banned"):
            k = self.arm()
            for value in True, False:
                self.f.cmd(
                    self.admin,
                    "user_control",
                    target=self.uid,
                    field=field,
                    value=value,
                    reason="风控核查",
                )
            self.owner = self.f.api("/login", data=self.creds)["token"]
            self.assertEqual(self.item(k)["state"], "restricted")
        k = self.arm()
        self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=100,
            takerPpm=500,
            expected="0",
        )
        self.assertEqual(self.item(k)["state"], "fees")
        k = self.arm()
        self.limit(self.maker, "SOL", "buy", ".5", 99)
        self.tick(("SOL", 103))
        r, d = self.result(k)
        self.assertNotEqual(r["fees"]["SOL"]["revision"], "0")
        self.assertEqual(d["totals"][0]["filled"], "0.5")
        self.verify(4, 1)

    def test_position_growth_reduction_and_manual_batch_supersede_exact_lots(self):
        old = self.lot("buy", "SOL", "1", 100)
        k = self.arm()
        self.lot("sell", "ETH", ".1", 2000)
        self.assertEqual(self.item(k)["state"], "changed")
        k = self.arm()
        self.limit(self.maker, "SOL", "buy", ".3", 100)
        self.limit(self.owner, "SOL", "sell", ".3", 100, intent="close", contract=old)
        self.assertEqual(self.item(k)["state"], "changed")
        k = self.arm()
        self.finish(self.start()["id"])
        self.assertEqual(self.item(k)["state"], "manual")
        self.verify(3, 0)

    def test_add_collateral_refreshes_starting_frame_before_trigger(self):
        c = self.lot("buy", "SOL", "1", 100)
        k = self.arm()
        p = self.f.api(
            "/positions/margin?contract=" + c + "&direction=add&amount=10", self.owner
        )["proposal"]
        self.f.cmd(
            self.owner,
            "position_margin",
            contract=c,
            direction="add",
            amount="10",
            quote=p["quote"],
        )
        self.wait_for(lambda: self.sql("SELECT dirty FROM pnl_watch") == [(0,)])
        self.tick(("SOL", 103))
        r, _ = self.result(k)
        self.assertEqual(
            (r["initial"]["items"][0]["margin"], r["trigger"]["items"][0]["margin"]),
            ("20", "30"),
        )
        self.verify()

    # Read models, work queue recovery, and independent reconciliation
    def test_customer_service_only_sees_selected_summary_and_admin_can_follow_batch(
        self,
    ):
        self.lot("buy", "SOL", "1", 100)
        k = self.arm()
        f = self.f
        self.read(self.support, scope="platform", want=403)
        self.read(self.maker, scope="platform", want=403)
        self.read(self.maker, uid=self.uid, want=403)
        self.assertIsNone(self.read(self.admin, scope="platform")["status"])
        self.assertEqual(
            self.read(self.admin, scope="platform", uid=self.uid, id=k)["status"][
                "lots"
            ],
            1,
        )
        ref = {"type": "pnl_target", "id": k}
        self.assertEqual(
            f.api("/tickets/records?type=pnl_target", self.owner)["items"][0]["key"],
            ref,
        )
        f.api("/tickets/receipt", self.peer, ref, want=422)
        ticket = f.cmd(self.owner, "ticket", body="请核对全平执行", receipt=ref)["id"]
        path = "/tickets/" + ticket + "/messages"
        self.assertIsNone(f.api(path, self.support)["caseReceipt"])
        f.cmd(self.support, "claim_ticket", id=ticket)
        self.tick(("SOL", 98))
        r, _ = self.result(k)
        receipt = f.api(path, self.support)["caseReceipt"]
        self.assertEqual(receipt["initial"]["state"], "armed")
        card = receipt["current"]
        self.assertEqual(
            (card["state"], card["observed"], card["batch"]), ("loss", "-2", r["batch"])
        )
        self.assertTrue(
            {"items", "positions", "quantity", "fees", "owner", "margin"}.isdisjoint(
                card
            )
        )
        self.assertEqual(self.read(self.admin, scope="platform", id=k)["items"], [r])
        self.verify()

    def test_commit_interruption_keeps_original_orders_and_replays_after_restart(self):
        f = self.f
        self.lot("buy", "SOL", "1", 100)
        k = self.arm()
        order = self.limit(self.owner, "SOL", "buy", ".1", 94)["id"]
        self.sql("""CREATE TRIGGER fail_decision BEFORE UPDATE OF decision ON pnl_targets
        WHEN NEW.batch IS NOT NULL BEGIN SELECT RAISE(ABORT,'post batch interruption'); END""")
        self.tick(("SOL", 104), ("SOL", 100))
        self.wait_for(lambda: self.sql("SELECT turn_ms FROM pnl_watch")[0][0] > 0)
        f.stop()
        self.assertEqual(
            self.sql("SELECT state FROM orders WHERE id=?", (order,)), [("open",)]
        )
        self.assertEqual(self.sql("SELECT count(*) FROM close_batches"), [(0,)])
        self.sql("DROP TRIGGER fail_decision")
        f.start()
        r, _ = self.result(k)
        self.assertEqual((r["trigger"]["total"], r["release"]), ("4", "1.88"))
        self.assertEqual(
            self.sql("SELECT state FROM orders WHERE id=?", (order,)), [("cancelled",)]
        )
        f.stop()
        f.start()
        self.assertEqual(self.sql("SELECT count(*) FROM close_batches"), [(1,)])
        self.verify()

    def test_missing_quotes_exclude_entire_portfolio_until_fresh(self):
        self.lot("buy", "SOL", "1", 100)
        self.lot("sell", "ETH", ".2", 2000)
        self.sql("DELETE FROM mark_samples WHERE symbol='ETH'")
        r = self.read()["status"]
        self.assertEqual(r["missingMark"], ["ETH"])
        self.assertIsNone(r["mark"])
        self.assertIsNone(r["contract"])
        self.plan(want=422)
        self.tick(("ETH", 2000))
        k = self.arm()
        self.cancel(k)
        self.verify(1, 0)

    def test_tampered_receipt_does_not_reconcile_even_with_guards_restored(self):
        self.lot("buy", "SOL", "1", 100)
        k = self.arm()
        self.tick(("SOL", 103))
        self.result(k)
        self.verify()
        self.f.stop()
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("UPDATE pnl_targets SET profit=5")
        for idx, statement in enumerate(
            [
                "UPDATE pnl_targets SET decision=json_set(decision,'$.frame.total','1000')",
                "UPDATE pnl_targets SET profit=5",
                "DELETE FROM audit WHERE action='pnl_target_end'",
            ]
        ):
            p = self.f.path / f"altered-{idx}.sqlite3"
            with (
                closing(sqlite3.connect(self.f.db)) as source,
                closing(sqlite3.connect(p)) as db,
                db,
            ):
                source.backup(db)
                guard = db.execute(
                    "SELECT sql FROM sqlite_schema WHERE name='pnl_immutable'"
                ).fetchone()[0]
                db.execute("DROP TRIGGER pnl_immutable")
                db.execute(statement)
                db.execute(guard)
            self.assertIn("资金总账", command(self.f, "audit-wallets", db=p, ok=False))
        self.f.start()

    # The plan and immediate-close sheets must not submit stale intent.
    def test_manual_quote_and_previews_invalidated_when_target_changed(self):
        self.lot("buy", "SOL", "1", 100)
        old = self.plan()
        immediate = self.quote()
        k = self.arm()
        self.start(immediate, want=422)
        self.assertEqual(self.quote()["pnlTarget"], k)
        self.assertEqual(
            self.f.api("/positions/history?state=open", self.owner)["pnlTarget"], k
        )
        self.cancel(k)
        self.f.api("/command", self.owner, old, uuid.uuid4().hex, want=422)
        self.verify(1, 0)

    def test_both_sides_same_symbol_reprice_and_keep_separate_limits(self):
        self.lot("buy", "SOL", "1", 100)
        self.lot("sell", "SOL", ".4", 100)
        k = self.arm(profit="1.2", loss=None)
        self.tick(("SOL", 102))
        r, d = self.result(k)
        self.assertEqual(
            [(i["side"], i["bound"], i["pnl"]) for i in r["trigger"]["items"]],
            [("short", "112.2", "-0.8"), ("long", "91.8", "2")],
        )
        self.assertEqual(len(d["totals"]), 2)
        self.verify()

    # Other authorized orders can be submitted while a plan is running.
    def test_later_perp_twap_entry_and_conditional_cancel_together_spot_survives(self):
        from test_perp_conditions import ConditionalEntries
        from test_perp_entry_exits import EntryExits
        from test_twap import Timed

        f, a = self.f, self.owner
        self.lot("buy", "SOL", "1", 100)
        k = self.arm()
        self.move(a, "spot", 100)

        def delayed(**kwargs):
            preview = Timed.quote(self, t=a, delay=60, **kwargs)
            return Timed.submit(self, q=preview, t=a)["id"]

        spot = delayed()
        schedule = delayed(
            market="futures", symbol="SOL", quantity="2", price="100", leverage=5
        )
        f.cmd(a, "twap_control", id=schedule, action="pause")
        condition = ConditionalEntries.condition(self, t=a, triggerPrice="108")["id"]
        entry = EntryExits.entry(self, t=a, price="99", take="108", stop="94")["id"]
        self.assertEqual(
            (self.read()["status"]["pending"]),
            {"orders": 1, "conditions": 2, "twap": 1, "reserve": "33"},
        )
        self.tick(("SOL", 104))
        r, _ = self.result(k)
        self.assertEqual((r["orders"], r["conditions"], r["release"]), (1, 2, "33"))
        self.assertEqual(
            {x["id"] for x in self.detail(r["batch"], view="conditions")["items"]},
            {condition, entry},
        )
        self.assertEqual(EntryExits.detail(self, entry, t=a)["state"], "cancelled")
        self.assertEqual(
            ConditionalEntries.info(self, condition, t=a)["state"], "cancelled"
        )
        self.assertEqual(Timed.detail(self, schedule, t=a)["plan"]["state"], "stopped")
        self.assertEqual(Timed.detail(self, spot, t=a)["plan"]["state"], "running")
        f.cmd(a, "twap_control", id=spot, action="cancel")
        self.verify()
        for audit in [
            "audit-entry-exits",
            "audit-perp-conditions",
            "audit-order-limits",
        ]:
            f.cli(audit)

    def test_stop_remaining_after_decision_does_not_restore_cancelled_orders(self):
        f = self.f
        self.lot("buy", "SOL", "1", 100)
        self.limit(self.maker, "SOL", "buy", "1", 99)
        ca.CloseAll.hold_worker(self)
        k = self.arm()
        held = self.limit(self.owner, "SOL", "buy", ".1", 95)["id"]
        self.tick(("SOL", 103))
        self.wait_for(lambda: self.item(k)["execution"] == "running")
        batch = self.item(k)["batch"]
        self.cancel(k, want=422)
        f.cmd(self.peer, "stop_close_all", id=batch, want=422)
        f.cmd(self.owner, "stop_close_all", id=batch)
        ca.CloseAll.unlock(self)
        self.assertEqual(
            (self.item(k)["execution"], self.item(k)["residual"]), ("stopped", 1)
        )
        self.assertEqual(
            self.sql("SELECT state FROM orders WHERE id=?", (held,)), [("cancelled",)]
        )
        self.assertEqual(self.read()["status"]["lots"], 1)
        self.assertEqual(self.sql("SELECT count(*) FROM close_batches"), [(1,)])
        self.verify()
