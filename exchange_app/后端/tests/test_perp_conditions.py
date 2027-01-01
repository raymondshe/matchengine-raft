"""Conditional futures entries against the real matching, clearing and command paths."""

import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command as ledger


class ConditionalEntries(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.uid, _ = self.user("conditional")
        self.b, _, _ = self.user("maker")
        self.c, _, _ = self.user("counter")
        for t in (self.b, self.c):
            self.fund(t)

    def fund(self, t):
        self.credit(t, 500)
        self.move(t, "futures", 500)

    def market(self):
        return self.f.api("/market?venue=perp&symbol=SOL")

    def mark(self, price):
        self.f.prices["SOL"] = price
        self.wait_for(lambda: self.market()["mark"]["price"] == str(price), 45)

    def info(self, oid, t=None):
        return self.f.api("/perp/conditions?id=" + oid, t or self.a)["items"][0]

    def condition(self, t=None, service=None, **patch):
        v = dict(
            venue="perp",
            side="buy",
            symbol="SOL",
            workingType="mark",
            direction="above",
            triggerPrice="102",
            quantity="1",
            leverage=5,
            type="limit",
            price="99",
        )
        for k, value in patch.items():
            if value is None:
                v.pop(k, None)
            else:
                v[k] = value
        return (service or self.f).cmd(t or self.a, "perp_conditional", **v)

    def trade(self, t, side, size, price, **kw):
        return self.order(
            t, side, size, price, sym="SOL", venue="perp", leverage=5, **kw
        )

    def print_at(self, px):
        self.trade(self.b, "sell", ".1", px)
        self.trade(self.c, "buy", ".1", px)

    def receipt(self, oid):
        return self.f.api("/orders/receipt?order=" + oid, self.a)["detail"]

    def tearDown(self):
        report = self.f.api("/perp/conditions/audit", self.admin)
        self.assertEqual(report["mismatches"], 0, report)
        super().tearDown()

    def test_defers_margin_checks_then_records_rejection_even_after_restart(self):
        nonce = uuid.uuid4().hex
        ack = self.condition(nonce=nonce)
        self.assertEqual(
            (ack["conditional"]["state"], ack["conditional"]["reference"]["price"]),
            ("armed", "100"),
        )
        self.f.stop()
        self.f.start()
        self.mark(102)
        p = self.info(ack["id"])
        self.assertEqual(
            (p["state"], p["child"], p["observation"]["mark"]["price"]),
            ("rejected", None, "102"),
        )
        self.assertTrue(p["reason"])
        self.assertEqual(self.condition(nonce=nonce), ack)
        self.fund(self.a)
        self.mark(103)
        self.assertEqual(self.info(ack["id"])["state"], "rejected")

    def test_deposit_after_approval_hold_only_at_trigger_then_limit_fills_and_reports(
        self,
    ):
        oid = self.condition()["id"]
        self.fund(self.a)
        self.assertEqual(self.wallet(self.a, "futures", field="held"), 0)
        self.mark(102)
        p = self.info(oid)
        self.assertEqual(
            (p["child"]["state"], p["child"]["price"], p["child"]["filled"]),
            ("open", "99", "0"),
        )
        self.assertEqual(str(self.wallet(self.a, "futures", field="held")), "19.8")
        self.trade(self.b, "sell", ".4", 99)
        self.trade(self.c, "sell", ".6", 99)
        child = self.info(oid)["child"]
        self.assertEqual(
            (
                child["state"],
                child["filled"],
                self.receipt(child["id"])["conditionalId"],
            ),
            ("filled", "1", oid),
        )
        self.assertEqual(self.f.api("/perp/conditions?id=" + oid, self.b)["items"], [])
        self.f.api("/perp/conditions?scope=platform", self.support, want=403)
        self.assertEqual(
            self.f.api("/perp/conditions?scope=platform", self.admin)["items"][0]["id"],
            oid,
        )

    def test_contract_source_markets_partial_exit_and_genuine_print(self):
        self.fund(self.a)
        self.condition(workingType="contract", want=422)
        self.print_at(100)
        oid = self.condition(
            direction="below",
            side="sell",
            workingType="contract",
            triggerPrice="98",
            price=None,
            type="market",
        )["id"]
        self.mark(98)
        self.assertEqual(self.info(oid)["state"], "armed")
        self.trade(self.b, "buy", ".3", 97)
        self.print_at(98)
        r = self.info(oid)
        self.assertEqual(
            (r["state"], r["child"]["filled"], r["child"]["state"]),
            ("triggered", "0.3", "cancelled"),
        )
        e = r["observation"]["contract"]
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(
                db.execute(
                    "SELECT created*1000+subsecond_ms,price FROM fills WHERE seq=?",
                    (e["fillSeq"],),
                ).fetchone(),
                (e["atMs"], 98 * 10**8),
            )

    def test_pinned_spread_guard_can_release_on_companion_tick(self):
        self.fund(self.a)
        self.print_at(100)

        def rule(expected, bps, t=None, want=200):
            return self.f.cmd(
                t or self.admin,
                "perp_trigger_rule",
                symbol="SOL",
                expected=expected,
                bps=bps,
                want=want,
            )

        rule("0", 100, self.a, 403)
        rev = rule("0", 100)["triggerRule"]["revision"]
        oid = self.condition(
            workingType="contract", priceProtect=True, ruleRevision=rev
        )["id"]
        rule(rev, 2000)
        self.condition(priceProtect=True, ruleRevision=rev, want=422)
        self.print_at(104)
        self.assertEqual(self.info(oid)["state"], "armed")
        self.mark(103)
        p = self.info(oid)
        self.assertEqual(
            (
                p["state"],
                p["protectionBps"],
                p["ruleRevision"],
                p["observation"]["source"],
            ),
            ("triggered", 100, rev, "mark"),
        )
        self.assertEqual(
            (p["observation"]["mark"]["price"], p["observation"]["contract"]["price"]),
            ("103", "104"),
        )

    def test_market_and_bbo_use_actual_book_at_trigger_and_keep_fee_version(self):
        self.fund(self.a)

        def fees(expected, ppm):
            return self.f.cmd(
                self.admin,
                "set_trade_fees",
                venue="perp",
                symbol="SOL",
                expected=expected,
                makerPpm=ppm,
                takerPpm=ppm,
                reason="条件开仓费率核对",
            )["revision"]

        rev = fees("0", 1000)
        first = self.condition(
            price=None, priceMatch="OPPONENT", timeInForce="FOK", feeRevision=rev
        )["id"]
        second = self.condition(
            price=None, priceMatch="OPPONENT", timeInForce="IOC", feeRevision=rev
        )["id"]
        missing = self.condition(price=None, priceMatch="OPPONENT_5")["id"]
        fees(rev, 5000)
        self.trade(self.b, "sell", ".4", 101)
        self.mark(102)
        p, q, r = map(self.info, (first, second, missing))
        self.assertEqual((p["child"]["state"], p["child"]["filled"]), ("expired", "0"))
        self.assertEqual(
            (q["child"]["state"], q["child"]["filled"], q["child"]["price"]),
            ("expired", "0.4", "101"),
        )
        self.assertEqual(
            self.receipt(q["child"]["id"])["pricing"]["priceMatch"], "OPPONENT"
        )
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(
                db.execute(
                    "SELECT CAST(revision AS text),paid FROM trade_fill_fees WHERE order_id=?",
                    (q["child"]["id"],),
                ).fetchone(),
                (rev, 4040000),
            )
        self.assertEqual((r["state"], r["child"]), ("rejected", None))

    def test_invalid_tickets_private_cancel_idempotency_two_workers(self):
        for invalid in (
            dict(triggerPrice="100"),
            dict(triggerPrice="102.001"),
            dict(quantity=".00001"),
            dict(type="market"),
            dict(direction="below"),
            dict(priceMatch="QUEUE"),
            dict(intent="close"),
            dict(ruleRevision="0"),
            dict(workingType="external"),
            dict(priceProtect="yes"),
            dict(goodTillDate=123),
        ):
            self.condition(**invalid, want=422)
        self.f.cmd(
            self.a,
            "order",
            symbol="SOL",
            venue="perp",
            side="buy",
            type="limit",
            price="99",
            quantity="1",
            leverage=5,
            triggerPrice="102",
            want=422,
        )
        n = uuid.uuid4().hex
        with second_service(self.f) as other:
            sync = Barrier(2)

            def submit(inst):
                sync.wait()
                return self.condition(nonce=n, service=inst)

            with ThreadPoolExecutor(2) as pool:
                a, b = pool.map(submit, (self.f, other))
            self.assertEqual(a, b)
            self.f.cmd(self.b, "cancel_perp_conditional", id=a["id"], want=422)
            n = uuid.uuid4().hex

            def cancel(inst):
                sync.wait()
                return inst.cmd(self.a, "cancel_perp_conditional", id=a["id"], nonce=n)

            with ThreadPoolExecutor(2) as pool:
                x, y = pool.map(cancel, (self.f, other))
            self.assertEqual(x, y)
        self.mark(102)
        self.assertEqual(self.info(a["id"])["state"], "cancelled")
        self.assertEqual(ledger(self.f, "audit-perp-conditions")["plans"], 1)

    def test_batch_side_filter_and_freeze_cancel_only_approved_owners(self):
        a = self.condition()["id"]
        b = self.condition(side="sell", direction="below", triggerPrice="97")["id"]
        other = self.condition(t=self.b)["id"]
        quote = self.f.api(
            "/orders/cancel-all/quote",
            self.a,
            dict(wallet="futures", symbol="SOL", side="sell", category="conditions"),
        )
        self.f.cmd(
            self.a,
            "cancel_all_orders",
            nonce=quote["id"],
            authorization=quote["authorization"],
        )
        self.assertEqual(self.info(b)["state"], "cancelled")
        self.assertEqual(self.info(a)["state"], "armed")
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="条件冻结核对",
        )
        self.assertEqual(self.info(a)["state"], "cancelled")
        self.assertEqual(self.info(other, self.b)["state"], "armed")
        maker_uid = self.me(self.b)["user"]["id"]
        self.f.cmd(self.admin,"user_control",target=maker_uid,field="banned",value=True,reason="验证封禁后停止待触发条件")
        stopped=self.f.api("/perp/conditions?scope=platform&id="+other,self.admin)["items"][0]
        self.assertEqual((stopped["state"],stopped["child"]),("cancelled",None))
        self.assertEqual(ledger(self.f, "audit-cancel-orders")["mismatches"], 0)

    def test_per_account_cap_frees_slot_and_signed_batch_excludes_later_plans(self):
        cap = self.market()["rules"]["conditionalOpen"]["maxPending"]
        self.assertEqual(cap, 200)
        with ThreadPoolExecutor(5) as pool:
            ids = list(pool.map(lambda _: self.condition()["id"], range(cap)))
        self.condition(want=422)
        self.condition(t=self.b)
        scope = dict(wallet="futures", symbol="SOL", side="buy", category="conditions")
        quote = self.f.api("/orders/cancel-all/quote", self.a, scope)
        self.f.cmd(self.a, "cancel_perp_conditional", id=ids[0])
        after = self.condition()["id"]
        self.f.cmd(
            self.a,
            "cancel_all_orders",
            nonce=quote["id"],
            authorization=quote["authorization"],
        )
        self.assertEqual(self.info(after)["state"], "armed")
        self.assertEqual(self.info(ids[-1])["state"], "cancelled")
        pending = self.f.api("/perp/conditions?state=armed", self.a)["items"]
        self.assertEqual([r["id"] for r in pending], [after])

    def test_both_entry_directions_and_gtx_cross_rejection(self):
        self.fund(self.a)
        up = self.condition(
            side="sell", triggerPrice="101", price="103", timeInForce="GTX"
        )["id"]
        down = self.condition(
            side="buy",
            direction="below",
            triggerPrice="99",
            price="101",
            timeInForce="GTX",
        )["id"]
        self.mark(101)
        self.assertEqual(self.info(up)["child"]["state"], "open")
        self.trade(self.b, "sell", ".2", 100)
        self.mark(99)
        p = self.info(down)
        self.assertEqual((p["state"], p["child"]), ("rejected", None))
        self.assertTrue(p["reason"])
        self.assertEqual(str(self.wallet(self.a, "futures", field="held")), "20.6")

    def test_contract_trigger_burst_commits_in_fifo_slices_after_process_restart(self):
        self.fund(self.a)
        self.print_at(100)
        with ThreadPoolExecutor(4) as pool:
            ids = list(
                pool.map(
                    lambda _: self.condition(
                        workingType="contract", quantity=".1", price="98"
                    )["id"],
                    range(59),
                )
            )

        def sql(statement):
            with closing(sqlite3.connect(self.f.db, timeout=8)) as db, db:
                return db.execute(statement).fetchall()

        # Pause only the worker of this disposable ledger after the initiating trade has committed.
        sql(
            "CREATE TRIGGER fixture_conditional_worker BEFORE UPDATE OF state ON perp_conditional_orders WHEN NEW.state='triggered' AND EXISTS(SELECT 1 FROM perp_conditional_dispatch) BEGIN SELECT RAISE(ABORT,'fixture interrupted continuation'); END"
        )
        self.print_at(102)
        self.assertEqual(
            sql(
                "SELECT state,count(*) FROM perp_conditional_orders GROUP BY state ORDER BY state"
            ),
            [("queued", 35), ("triggered", 24)],
        )
        self.assertEqual(self.market()["riskAdmission"]["reason"], "conditions")
        self.f.cmd(self.a, "cancel_perp_conditional", id=ids[-1], want=503)
        # Same ledger can serve another market while its SOL opening queue waits.
        self.order(self.b, "buy", ".01", 2000, sym="ETH", venue="perp", leverage=5)
        self.f.stop()
        sql("DROP TRIGGER fixture_conditional_worker")
        self.f.start()
        self.wait_for(
            lambda: len(
                sql("SELECT 1 FROM perp_conditional_orders WHERE state='triggered'")
            )
            == 59,
            35,
        )
        self.assertEqual(
            sql(
                "SELECT COUNT(DISTINCT event),COUNT(DISTINCT child) FROM perp_conditional_orders"
            ),
            [(1, 59)],
        )
        self.assertFalse(sql("SELECT 1 FROM perp_conditional_dispatch"))
        rows = sql(
            "SELECT o.seq FROM perp_conditional_orders p JOIN orders o ON o.id=p.child ORDER BY p.seq"
        )
        self.assertEqual(rows, sorted(rows))
        self.assertEqual(str(self.wallet(self.a, "futures", field="held")), "115.64")

    def test_active_risk_slice_guards_open_conditional_and_attached_order_commands(
        self,
    ):
        import time

        self.fund(self.a)
        pending = self.condition()["id"]
        primary = dict(
            venue="perp",
            symbol="SOL",
            type="limit",
            side="buy",
            price="97",
            quantity="1",
            leverage=5,
            entryExit={"workingType": "mark", "takeProfit": "105", "stopLoss": "92"},
        )
        primary_id = self.f.cmd(self.a, "perp_entry_order", **primary)["id"]
        with closing(sqlite3.connect(self.f.db)) as db, db:
            sample, px = db.execute(
                "SELECT observed_ms,price FROM mark_samples WHERE symbol='SOL' ORDER BY observed_ms DESC LIMIT 1"
            ).fetchone()
            now = int(time.time() * 1000)
            seq = db.execute(
                "INSERT INTO perp_risk_runs(symbol,observed_ms,mark,received_ms,started_ms,turn_ms,stage,track_trades) VALUES('SOL',?,?,?,?,?,'conditions',1)",
                (sample, px, now, now, now + 60000),
            ).lastrowid
        self.condition(want=503)
        self.f.cmd(self.a, "cancel_perp_conditional", id=pending, want=503)
        self.f.cmd(self.a, "perp_entry_order", want=503, **primary)
        self.f.cmd(self.a, "cancel_entry_exit", id=primary_id, want=503)
        self.assertEqual(self.info(pending)["state"], "armed")
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("UPDATE perp_risk_runs SET turn_ms=0 WHERE seq=?", (seq,))
        self.wait_for(lambda: self.market()["riskSettlement"]["stage"] == "done")
        self.f.cmd(self.a, "cancel_perp_conditional", id=pending)
        self.f.cmd(self.a, "cancel_entry_exit", id=primary_id)

    def test_close_all_includes_armed_conditions_outside_the_open_lot(self):
        self.fund(self.a)
        self.order(self.a, "buy", ".01", 2000, sym="ETH", venue="perp", leverage=5)
        self.order(self.b, "sell", ".01", 2000, sym="ETH", venue="perp", leverage=5)
        oid = self.condition()["id"]
        quote = self.f.api("/positions/close-all/quote", self.a)
        self.f.cmd(self.a, "position_close_all", authorization=quote["authorization"])
        self.assertEqual(self.info(oid)["state"], "cancelled")
        self.assertEqual(ledger(self.f, "audit-close-all")["mismatches"], 0)

    def test_later_print_never_opens_before_its_close_releases_collateral(self):
        self.credit(self.a, 21)
        self.move(self.a, "futures", 21)
        self.trade(self.a, "sell", "1", 100)
        self.trade(self.c, "buy", "1", 100)
        lot = self.f.api("/positions/risk?symbol=SOLUSDT", self.a)["selected"]["id"]
        self.f.cmd(
            self.a,
            "position_exit",
            symbol="SOL",
            contract=lot,
            workingType="contract",
            sizeMode="all",
            stopLoss={"trigger": "104", "execution": "market"},
        )
        plan = self.condition(
            workingType="contract", triggerPrice="104", quantity=".5"
        )["id"]
        self.assertEqual(self.wallet(self.a, "futures"), 1)
        self.trade(self.b, "sell", ".1", 102)
        self.trade(self.b, "sell", ".1", 104)
        self.trade(self.b, "sell", "1", "104.50")
        self.trade(self.c, "buy", ".2", 104)
        p = self.info(plan)
        self.assertEqual(
            (p["state"], p["observation"]["contract"]["price"]),
            ("triggered", "104"),
            p.get("reason"),
        )
        self.assertEqual((p["child"]["state"], p["child"]["price"]), ("open", "99"))
        self.assertEqual(str(self.wallet(self.a, "futures", field="held")), "9.9")
