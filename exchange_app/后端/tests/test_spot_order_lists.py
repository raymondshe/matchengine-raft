"""Full-fill activation, collateral and historical evidence through authenticated Rust APIs."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import sqlite3
import uuid

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_spot_conditions import leg
from test_ledger_recovery import command


def pending(sizing="net", **extra):
    return {
        **dict(sizing=sizing, takeProfit=leg("maker", 2200), stopLoss=leg("limit", 1850, 1900, "IOC")),
        **({"quantity": ".1"} if sizing == "fixed" else {}),
        **extra,
    }


class ListFixture(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.owner, _ = self.user("list-customer")
        self.b, _, _ = self.user("list-maker")
        self.c, _, _ = self.user("list-buyer")
        self.credit(self.a, 2000)
        self.move(self.a, "spot", 2000)
        self.credit(self.b, 4, native=True)
        self.move(self.b, "spot", 4, "ETH")
        self.credit(self.c, 2000)
        self.move(self.c, "spot", 2000)

    def body(self, follow=None, **options):
        return {
            **dict(
                kind="spot_order_list",
                venue="spot",
                wallet="spot",
                symbol="ETH",
                side="buy",
                type="limit",
                price="2000",
                quantity=".1",
                followUp=follow if follow is not None else pending(),
            ),
            **options,
        }

    def submit(self, body=None, nonce=None, want=200, account=None):
        return self.f.api("/command", account or self.a, body or self.body(), nonce or uuid.uuid4().hex, want)

    def item(self, oid, user=None):
        return self.f.api("/spot/order-lists?id=" + oid, user or self.a)["items"][0]

    def ack(self, body, nonce):
        return self.f.api("/orders/receipt", self.a, body, nonce)["item"]

    def audit_lists(self, count):
        result = self.f.api("/fees/audit", self.admin)
        self.assertEqual(
            (result["mismatches"], result["orderLists"]), (0, {"lists": count, "mismatches": 0, "issues": []})
        )


class Lists(ListFixture):
    def test_partial_then_final_fill_oco_observes_next_print_and_closes_exactly_once(self):
        body = self.body()
        nonce = uuid.uuid4().hex
        result = self.submit(body, nonce)
        oid = result["id"]
        self.assertEqual(result["followUp"]["state"], "waiting")
        self.assertEqual(self.wallet(self.a, "spot", "USDT", "held"), 200)
        self.order(self.b, "sell", ".04", 2000)
        r = self.item(oid)
        self.assertEqual((r["working"]["filled"], r["state"], r["plan"]), ("0.04", "waiting", None))
        self.assertEqual(self.wallet(self.a, "spot", "ETH", "held"), 0)
        self.f.stop()
        self.f.start()
        self.order(self.b, "sell", ".06", 2000)
        r = self.item(oid)
        self.assertEqual((r["state"], r["actual"], r["activationFill"]["price"]), ("armed", "0.1", "2000"))
        self.assertEqual(self.wallet(self.a, "spot", "ETH", "held"), Decimal(".1"))
        self.order(self.c, "buy", ".11", 1890)
        self.order(self.b, "sell", ".01", 1890)
        r = self.item(oid)
        self.assertEqual(
            (r["state"], r["winner"], r["child"]["filled"], r["child"]["remaining"]),
            ("filled", "stopLoss", "0.1", "0"),
        )
        self.assertEqual(self.wallet(self.a, "spot", "ETH", "held"), 0)
        self.assertEqual(self.wallet(self.a, "spot"), 1989)
        self.assertEqual(self.ack(body, nonce), result)
        self.assertEqual(self.submit(body, nonce), result)
        self.audit_lists(1)

    def test_fee_net_is_rounded_to_lot_step_and_secondary_uses_the_committed_schedule(self):
        schedule = self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="spot",
            symbol="ETH",
            makerPpm=1300,
            takerPpm=1700,
            expected="0",
            reason="隔离费率",
        )["revision"]
        oid = self.submit(self.body(feeRevision=schedule))["id"]
        self.order(self.b, "sell", ".04", 2000)
        self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="spot",
            symbol="ETH",
            makerPpm=10000,
            takerPpm=20000,
            expected=schedule,
            reason="后续生效",
        )
        self.order(self.b, "sell", ".06", 2000)
        r = self.item(oid)
        self.assertEqual((r["actual"], r["feeRevision"], r["state"]), ("0.0998", schedule, "armed"))
        self.assertEqual(self.wallet(self.a, "spot", "ETH"), Decimal(".00007"))
        self.order(self.c, "buy", ".0998", 2200)
        r = self.item(oid)
        self.assertEqual((r["winner"], r["child"]["filled"]), ("takeProfit", "0.0998"))
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(
                db.execute("SELECT revision FROM trade_spot_plan_fees WHERE plan=?", (r["plan"],)).fetchone(),
                (int(schedule),),
            )
        self.audit_lists(1)

    def test_secondary_failure_commits_primary_only_and_records_precise_reason(self):
        self.order(self.b, "sell", ".1", 1850)
        first = self.submit()["followUp"]
        self.assertEqual(
            (first["state"], first["working"]["filled"], first["activationFill"]["price"]),
            ("rejected", "0.1", "1850"),
        )
        self.assertIn("止损", first["reason"])
        self.order(self.b, "sell", ".1", 2000)
        second = self.submit(self.body(pending("fixed", quantity=".5")))["followUp"]
        self.assertEqual((second["state"], second["actual"], second["plan"]), ("rejected", "0.5", None))
        self.assertEqual(self.wallet(self.a, "spot", "ETH"), Decimal(".2"))
        self.assertEqual(self.wallet(self.a, "spot", "ETH", "held"), 0)
        self.assertEqual(self.f.api("/spot/conditions", self.a)["items"], [])
        self.audit_lists(2)

    def test_partial_ioc_post_only_and_two_process_order_replay_and_cancel(self):
        self.order(self.b, "sell", ".05", 2000)
        r = self.submit(self.body(timeInForce="IOC"))["followUp"]
        self.assertEqual((r["activation"], r["working"]["filled"], r["plan"]), ("cancelled", "0.05", None))
        body = self.body(type="limit_maker")
        nonce = uuid.uuid4().hex
        with second_service(self.f) as peer, ThreadPoolExecutor(6) as pool:
            entries = list(
                pool.map(lambda i: (self.f, peer)[i % 2].api("/command", self.a, body, nonce), range(6))
            )
            self.assertTrue(all(r == entries[0] for r in entries))
            oid = entries[0]["id"]
            self.order(self.b, "sell", ".02", 2000)
            n = uuid.uuid4().hex
            cancel = dict(kind="cancel_spot_list", id=oid, expected="waiting")
            outs = list(
                pool.map(lambda i: (self.f, peer)[i % 2].api("/command", self.a, cancel, n), range(6))
            )
            self.assertTrue(all(out == outs[0] for out in outs))
            self.assertEqual(peer.api("/spot/conditions/receipt", self.a, cancel, n)["item"], outs[0])
        self.assertEqual(self.item(oid)["working"]["filled"], "0.02")
        self.assertEqual(self.wallet(self.a, "spot", "ETH"), Decimal(".07"))
        self.assertEqual(self.wallet(self.a, "spot", "USDT", "held"), 0)
        self.audit_lists(2)

    def test_maker_and_taker_lists_activated_by_same_trade_and_privacy(self):
        first = self.submit()["id"]
        buyback = {"sizing": "fixed", "quantity": ".05", "stopLoss": leg("limit", 2200, 2120, "GTC")}
        second = self.submit(self.body(buyback, side="sell"), account=self.b)["id"]
        a = self.item(first)
        b = self.item(second, self.b)
        self.assertEqual(a["activationFill"], b["activationFill"])
        self.assertEqual((a["side"], b["side"], a["state"], b["state"]), ("sell", "buy", "armed", "armed"))
        self.f.api("/spot/order-lists?id=" + first, self.b, want=404)
        self.f.api("/spot/order-lists?scope=platform", self.support, want=403)
        self.f.api("/spot/order-lists", want=401)
        staff = self.f.api("/spot/order-lists?scope=platform&limit=1", self.admin)
        self.assertEqual(staff["items"][0]["id"], second)
        self.assertEqual(
            self.f.api("/spot/order-lists?scope=platform&limit=1&before=" + staff["next"], self.admin)[
                "items"
            ][0]["id"],
            first,
        )
        self.f.cmd(self.b, "cancel_spot_list", id=first, expected="armed", want=404)
        self.f.cmd(self.a, "cancel_spot_list", id=first, expected="waiting", want=409)
        self.f.cmd(self.a, "cancel_spot_list", id=first, expected="armed", expectedPlan=a["plan"])
        self.assertEqual(self.wallet(self.a, "spot", "ETH", "held"), 0)
        self.audit_lists(2)

    def test_regular_orders_configuration_validation_freeze_and_fok_rollback(self):
        for payload in (
            self.body(type="market"),
            self.body(venue="perp"),
            self.body(kind="order"),
            self.body(pending("net", quantity=".1")),
            self.body(pending("fixed", quantity="0.00001")),
            self.body(pending(stopLoss=leg("limit", 1850, 2200))),
            self.body(pending(owner="bad")),
            self.body(pending(stopLoss=dict(execution="market", trigger="1900", price="1850", replace="x"))),
        ):
            self.submit(payload, want=422)
        n = self.submit(self.body(timeInForce="FOK"))["followUp"]
        self.assertEqual(n["activation"], "cancelled")
        maker = self.submit()["id"]
        # A FOK seller has enough displayed demand only if it trades with itself.
        self.f.cmd(
            self.b, "transfer", asset="USDT", quantity="1", **{"from": "spot", "to": "funding"}, want=422
        )
        self.credit(self.b, 300)
        self.move(self.b, "spot", 300)
        self.order(self.b, "buy", ".05", 1990)
        failed = self.order(self.b, "sell", ".15", 1990, timeInForce="FOK")
        self.assertEqual(failed["filled"], "0")
        self.assertEqual(self.item(maker)["state"], "waiting")
        self.f.cmd(
            self.admin, "user_control", target=self.owner, field="frozen", value=True, reason="隔离冻结"
        )
        self.assertEqual(self.item(maker)["state"], "cancelled")
        self.audit_lists(2)

    def test_margin_fixed_and_receipt_mutation_detection(self):
        self.move(self.a, "margin:ETH", 500, source="spot")
        oid = self.submit(self.body(pending("fixed", quantity=".05"), wallet="margin"))["id"]
        self.order(self.b, "sell", ".1", 2000)
        r = self.item(oid)
        self.assertEqual((r["wallet"], r["state"], r["actual"]), ("margin:ETH", "armed", "0.05"))
        self.audit_lists(1)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE spot_order_lists SET stop_leg=replace(stop_leg,'1850','1860') WHERE working_id=?",
                (oid,),
            )
        report = self.f.api("/fees/audit", self.admin)
        self.assertEqual(report["orderLists"]["mismatches"], 1)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DELETE FROM spot_order_lists WHERE working_id=?", (oid,))
        self.assertEqual(self.f.api("/fees/audit", self.admin)["orderLists"]["mismatches"], 1)

    def test_encrypted_restore_preserves_pending_and_armed_orders(self):
        first = self.submit()["id"]
        self.order(self.b, "sell", ".1", 2000)
        second = self.submit()["id"]
        key = self.f.path / "lists.agekey"
        destination = self.f.path / "restored"
        recipient = command(self.f, "ledger-recovery-key", key)["recipient"]
        pin = command(self.f, "ledger-backup-authority")["authority"]
        command(self.f, "backup-ledger", recipient, self.f.path / "snapshot")
        restored = command(self.f, "restore-ledger", self.f.path / "snapshot", pin, key, destination)
        self.assertEqual((restored["state"], restored["mismatches"]), ("review", 0))
        self.assertEqual(
            command(self.f, "audit-spot-lists", db=destination / "exchange.sqlite3"),
            dict(lists=2, mismatches=0, issues=[]),
        )
        with closing(sqlite3.connect(destination / "exchange.sqlite3")) as db:
            self.assertEqual(
                dict(db.execute("SELECT working_id,state FROM spot_order_lists")),
                {first: "activated", second: "waiting"},
            )

    def test_incoming_taker_sweeps_both_entry_and_trigger_in_order(self):
        oid = self.submit(
            self.body(
                pending(takeProfit=leg("limit", 2190, 2200, "GTC"), stopLoss=leg("limit", 1900, 1950, "IOC"))
            )
        )["id"]
        self.order(self.c, "buy", ".12", 1940)
        self.order(self.b, "sell", ".12", 1900)
        r = self.item(oid)
        self.assertEqual((r["state"], r["winner"], r["child"]["filled"]), ("filled", "stopLoss", "0.1"))
        conditional = self.f.api("/spot/conditions?id=" + r["plan"], self.a)["items"][0]
        self.assertGreater(int(conditional["observedSeq"]), int(r["activationFill"]["seq"]))
        self.assertEqual((conditional["referencePrice"], conditional["observedPrice"]), ("2000", "1940"))
        self.audit_lists(1)

    def test_stp_quantity_never_counts_as_eligible_working_fill(self):
        self.credit(self.a, 1, native=True)
        self.move(self.a, "spot", 1, "ETH")
        oid = self.submit()["id"]
        self.order(self.a, "sell", ".04", 2000, selfTradePreventionMode="DECREMENT")
        self.order(self.b, "sell", ".06", 2000)
        r = self.item(oid)
        self.assertEqual(
            (r["working"]["filled"], r["working"]["prevented"], r["activation"], r["plan"]),
            ("0.06", "0.04", "cancelled", None),
        )
        self.audit_lists(1)

    def test_bulk_cancellation_and_partial_exit_releases_only_remaining_collateral(self):
        oid = self.submit()["id"]

        def cancel(kind):
            q = self.f.api(
                "/orders/cancel-all/quote",
                self.a,
                dict(wallet="spot", symbol="ETH", side="all", category=kind),
            )
            return self.f.cmd(self.a, "cancel_all_orders", authorization=q["authorization"])

        cancel("orders")
        self.assertEqual(self.item(oid)["activation"], "cancelled")
        oid = self.submit()["id"]
        self.order(self.b, "sell", ".1", 2000)
        self.order(self.c, "buy", ".035", 2200)
        self.assertEqual(self.item(oid)["state"], "working")
        cancel("conditions")
        r = self.item(oid)
        self.assertEqual(
            (r["state"], r["child"]["filled"], r["child"]["remaining"]), ("cancelled", "0.035", "0.065")
        )
        self.assertEqual(self.wallet(self.a, "spot", "ETH"), Decimal(".065"))
        self.assertEqual(self.wallet(self.a, "spot", "ETH", "held"), 0)
        self.audit_lists(2)

    def test_failed_storage_write_rolls_back_final_fill_then_retries_with_original_nonce(self):
        oid = self.submit()["id"]
        self.order(self.b, "sell", ".03", 2000)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("""CREATE TRIGGER fixture_stop_list BEFORE UPDATE OF plan ON spot_order_lists
                BEGIN SELECT RAISE(ABORT,'fixture storage interruption'); END""")
        nonce = uuid.uuid4().hex
        body = dict(
            kind="order", venue="spot", symbol="ETH", price="2000", quantity=".07", type="limit", side="sell"
        )
        self.submit(body, nonce, 500, self.b)
        self.assertEqual(
            (self.item(oid)["working"]["filled"], self.wallet(self.a, "spot", "ETH")),
            ("0.03", Decimal(".03")),
        )
        self.assertEqual(self.f.api("/spot/conditions", self.a)["items"], [])
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER fixture_stop_list")
        self.submit(body, nonce, 200, self.b)
        self.submit(body, nonce, 200, self.b)
        self.assertEqual(self.item(oid)["actual"], "0.1")
        self.audit_lists(1)

    def test_replacement_lineage_and_stale_cancellation_follow_the_verified_active_version(self):
        oid = self.submit()["id"]
        self.order(self.b, "sell", ".1", 2000)
        original = self.item(oid)
        changed = self.f.cmd(
            self.a,
            "spot_condition",
            wallet="spot",
            symbol="ETH",
            side="sell",
            quantity=".07",
            takeProfit=leg("maker", 2300),
            stopLoss=leg("limit", 1810, 1850, "IOC"),
            replace=original["plan"],
        )
        r = self.item(oid)
        self.assertEqual(
            (r["planRevision"], r["initialPlan"], r["plan"], r["actual"], r["effectiveQuantity"]),
            (2, original["plan"], changed["id"], "0.1", "0.07"),
        )
        self.assertEqual((r["takeProfit"]["price"], r["effectiveTake"]["price"]), ("2200", "2300"))
        self.assertEqual(
            [x["id"] for x in self.f.api("/spot/conditions?list=" + oid, self.a)["items"]],
            [changed["id"], original["plan"]],
        )
        self.assertEqual(self.f.api("/spot/conditions?list=" + oid, self.b)["items"], [])
        self.f.cmd(
            self.a, "cancel_spot_list", id=oid, expected="armed", expectedPlan=original["plan"], want=409
        )
        self.f.cmd(self.a, "cancel_spot_list", id=oid, expected="armed", expectedPlan=changed["id"])
        self.assertEqual(self.item(oid)["state"], "cancelled")
        self.audit_lists(1)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DELETE FROM spot_list_versions WHERE working_id=? AND revision=2", (oid,))
        self.assertGreater(self.f.api("/fees/audit", self.admin)["orderLists"]["mismatches"], 0)

    def test_open_primary_amendment_cannot_discard_the_linked_exit(self):
        row = self.submit()["followUp"]

        def private_working_list():
            orders = self.me(self.a)["orders"]
            return next(order["order_list_id"] for order in orders if order["id"] == row["id"])

        self.assertEqual(private_working_list(), row["id"])
        self.assertFalse(any(order.get("order_list_id") == row["id"] for order in self.me(self.b)["orders"]))
        body = dict(
            kind="amend_order",
            id=row["id"],
            venue="spot",
            wallet="spot",
            symbol="ETH",
            price="1970",
            remaining=".08",
            expected=dict(revision="0", quantity=".1", price="2000", remaining=".1"),
        )
        self.assertIn("组合", self.submit(body, want=422)["error"])
        self.assertEqual(self.item(row["id"])["working"]["remaining"], "0.1")
        self.order(self.b, "sell", ".1", 2000)
        self.assertIsNone(private_working_list())

    def test_reduction_keeps_activation_evidence_and_settles_only_the_retained_amount(self):
        oid = self.submit()["id"]
        self.order(self.b, "sell", ".1", 2000)
        plan = self.item(oid)["plan"]
        terms = self.f.api("/spot/conditions?id=" + plan, self.a)["items"][0]["reductionTerms"]
        ack = self.f.cmd(self.a, "reduce_spot_condition", id=plan, remaining=".08", expected=terms)
        self.assertEqual((ack["released"], ack["remaining"]), ("0.02", "0.08"))
        self.order(self.c, "buy", ".09", 1890)
        self.order(self.b, "sell", ".01", 1890)
        row = self.item(oid)
        self.assertEqual(
            (row["actual"], row["effectiveQuantity"], row["child"]["filled"]), ("0.1", "0.08", "0.08")
        )
        self.assertEqual(self.wallet(self.a, "spot", "ETH"), Decimal(".02"))
        self.assertEqual(self.wallet(self.a, "spot", "ETH", "held"), 0)
        self.assertEqual(self.wallet(self.a, "spot"), Decimal("1951.2"))
        self.audit_lists(1)
