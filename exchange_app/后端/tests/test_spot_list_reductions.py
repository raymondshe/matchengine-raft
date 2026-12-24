"""Change a resting working leg or a not-yet-activated pending leg through the actual ledger."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import sqlite3
import uuid

import test_spot_order_lists as lists


class WaitingSizes(lists.ListFixture):
    def reduce_body(self, oid, leg, size):
        return dict(
            kind="reduce_spot_list",
            id=oid,
            leg=leg,
            remaining=size,
            expected=self.item(oid)["reductionTerms"],
        )

    def history(self, oid, params="", owner=None, want=200):
        return self.f.api(
            "/spot/order-lists/" + oid + "/reductions" + params,
            owner or self.a,
            want=want,
        )

    def test_working_preserves_queue_locked_fee_dust_and_accepted_receipts(self):
        rev = self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="spot",
            symbol="ETH",
            makerPpm=1300,
            takerPpm=1300,
            expected="0",
            reason="减量手续费",
        )["revision"]
        place = self.body(lists.pending("proceeds"), feeRevision=rev)
        original_nonce = uuid.uuid4().hex
        assigned = self.submit(place, original_nonce)
        oid = assigned["id"]
        later = self.order(self.c, "buy", ".1", 2000)
        self.order(self.b, "sell", ".04", 2000)
        change = self.reduce_body(oid, "working", ".03")
        key = uuid.uuid4().hex
        item = self.submit(change, key)
        self.assertEqual(
            (item["released"], item["repaid"], item["available"], item["asset"]),
            ("60", "0", "60", "USDT"),
        )
        self.assertEqual(item["before"]["lockedProceeds"], "0.039948")
        self.assertTrue(item["movement"] and item["amendment"])
        moves = self.f.api("/wallets/history?wallet=spot&asset=USDT", self.a)["items"]
        flow = next(m for m in moves if m["seq"] == item["movement"])
        self.assertEqual(
            flow["listReduction"], {"order": oid, "revision": item["revision"]}
        )
        self.assertEqual(
            self.history(oid, "?revision=" + item["revision"])["items"], [item]
        )
        self.history(oid, "?revision=1000", want=404)
        self.history(oid, "?revision=" + item["revision"], self.c, want=404)
        self.assertEqual(self.submit(change, key), item)
        self.assertEqual(
            self.f.api("/spot/conditions/receipt", self.a, change, key)["item"], item
        )
        self.assertEqual(self.wallet(self.a, "spot", "ETH", "held"), Decimal(".039948"))
        self.assertEqual(self.wallet(self.a, "spot", "USDT", "held"), Decimal(60))
        amended = self.item(oid)
        self.assertEqual(
            (amended["working"]["quantity"], amended["working"]["filled"]),
            ("0.07", "0.04"),
        )
        self.order(self.b, "sell", ".03", 2000)
        ready = self.item(oid)
        self.assertEqual(
            (ready["state"], ready["actual"], ready["proceeds"]["returned"]),
            ("armed", "0.0699", "0.000009"),
        )
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(
                db.execute(
                    "SELECT remaining FROM orders WHERE id=?", (later["id"],)
                ).fetchone()[0],
                10_000_000,
            )
        self.assertEqual(self.history(oid)["items"], [item])
        self.assertEqual(self.submit(place, original_nonce), assigned)
        self.audit_lists(1)

    def test_fixed_oco_independent_sizes_history_and_execution(self):
        placement = self.body(lists.pending("fixed"))
        key = uuid.uuid4().hex
        initial = self.submit(placement, key)
        oid = initial["id"]
        self.order(self.b, "sell", ".04", 2000)
        one = self.submit(self.reduce_body(oid, "pending", ".07"))
        self.assertEqual(
            (one["released"], one["movement"], one["amendment"]), ("0", None, None)
        )
        two = self.submit(self.reduce_body(oid, "pending", ".045"))
        three = self.submit(self.reduce_body(oid, "working", ".03"))
        q = self.item(oid)
        self.assertEqual(
            (q["specified"], q["originalSpecified"], q["working"]["remaining"]),
            ("0.045", "0.1", "0.03"),
        )
        self.assertEqual(self.submit(placement, key), initial)
        self.assertEqual(self.history(oid, "?limit=2")["items"], [three, two])
        self.assertEqual(
            self.history(oid, "?before=" + two["revision"])["items"], [one]
        )
        self.order(self.b, "sell", ".03", 2000)
        self.assertEqual(self.item(oid)["actual"], "0.045")
        self.order(self.c, "buy", ".055", 1890)
        self.order(self.b, "sell", ".01", 1890)
        last = self.item(oid)
        self.assertEqual((last["state"], last["child"]["filled"]), ("filled", "0.045"))
        self.assertEqual(self.wallet(self.a, "spot", "ETH"), Decimal(".025"))
        self.audit_lists(1)

    def test_pending_after_partial_stale_fill_limits_scope_and_bulk(self):
        oid = self.submit(self.body(lists.pending("fixed")))["id"]
        scope = dict(wallet="spot", symbol="ETH", side="buy", category="orders")
        quote = self.f.api("/orders/cancel-all/quote", self.a, scope)
        old = self.reduce_body(oid, "pending", ".08")
        self.order(self.b, "sell", ".04", 2000)
        self.submit(old, want=409)
        base = self.reduce_body(oid, "pending", ".08")
        for size in (".1001", ".1", "0", "-.01", ".0002", ".02001"):
            self.submit(dict(base, remaining=size), want=422)
        self.submit(dict(base, price="1"), want=422)
        self.submit(base, account=self.c, want=404)
        out = self.submit(base)
        self.history(oid, owner=self.c, want=404)
        self.history(oid, "?scope=platform", owner=self.c, want=403)
        self.assertEqual(
            self.history(oid, "?scope=platform", self.admin)["items"], [out]
        )
        self.f.cmd(
            self.a,
            "cancel_spot_list",
            id=oid,
            expected="waiting",
            expectedPlan=None,
            want=409,
        )
        self.f.cmd(self.a, "cancel_all_orders", authorization=quote["authorization"])
        self.assertEqual(self.item(oid)["state"], "waiting")
        fresh = self.f.api("/orders/cancel-all/quote", self.a, scope)
        self.f.cmd(self.a, "cancel_all_orders", authorization=fresh["authorization"])
        self.assertEqual(self.item(oid)["state"], "cancelled")
        self.assertEqual(self.wallet(self.a, "spot", "USDT", "held"), 0)
        self.audit_lists(1)

    def test_frozen_or_failed_write_preserves_both_legs_and_retry(self):
        for wallet in ("margin", "spot"):
            for symbol in ("ETH", "BTC", "SOL", "BNB"):
                self.assertTrue(
                    self.f.api(
                        "/market?venue=spot&wallet=" + wallet + "&symbol=" + symbol
                    )["rules"]["amendAllowed"]
                )
        oid = self.submit(self.body(lists.pending("fixed")))["id"]
        body = self.reduce_body(oid, "working", ".05")
        nonce = uuid.uuid4().hex
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "CREATE TRIGGER fixture_size_failure BEFORE INSERT ON spot_list_reductions BEGIN SELECT RAISE(ABORT,'receipt storage temporarily unavailable'); END"
            )
        self.submit(body, nonce, want=500)
        self.assertEqual(self.wallet(self.a, "spot", "USDT", "held"), 200)
        self.assertEqual(self.item(oid)["reductionTerms"], body["expected"])
        self.assertEqual(self.history(oid)["items"], [])
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER fixture_size_failure")
        done = self.submit(body, nonce)
        self.assertEqual(done["released"], "100")
        other = self.reduce_body(oid, "pending", ".02")
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.owner,
            field="frozen",
            value=True,
            reason="组合单冻结回归",
        )
        self.submit(other, want=403)
        self.assertEqual(self.item(oid)["state"], "cancelled")
        self.assertEqual(self.history(oid)["items"], [done])
        self.audit_lists(1)

    def test_competing_reductions_and_replay_on_second_writer(self):
        oid = self.submit()["id"]
        stale = self.reduce_body(oid, "working", ".08")
        nonce = uuid.uuid4().hex
        with (
            lists.second_service(self.f) as other,
            ThreadPoolExecutor(max_workers=2) as pool,
        ):

            def request(api):
                return api("/command", self.a, stale, nonce)

            items = list(pool.map(request, [self.f.api, other.api]))
            self.assertEqual(items[0], items[1])
        self.assertEqual(len(self.history(oid)["items"]), 1)
        self.submit(stale, want=409)
        self.submit(dict(stale, remaining=".06"), nonce, want=422)
        self.submit(self.reduce_body(oid, "pending", ".01"), want=422)
        self.assertEqual(self.wallet(self.a, "spot", "USDT", "held"), 160)
        cut = self.item(oid)
        self.f.cmd(
            self.a,
            "cancel_spot_list",
            id=oid,
            expected="waiting",
            expectedPlan=None,
            listRevision=cut["listRevision"],
        )
        self.audit_lists(1)

    def test_isolated_buy_returns_borrowed_amount_and_activates_fixed_child(self):
        self.credit(self.admin, 1000)
        self.f.cmd(self.admin, "fund_pool", asset="USDT", quantity="1000")
        self.credit(self.a, ".25", native=True)
        self.move(self.a, "margin:ETH", ".25", "ETH")
        self.move(self.a, "margin:ETH", 30, source="spot")
        self.order(self.b, "sell", ".01", 2000)
        self.order(self.c, "buy", ".01", 2000)
        placed = self.body(
            lists.pending("fixed", quantity=".02"),
            wallet="margin",
            sideEffectType="MARGIN_BUY",
            maxBorrow="170",
            autoRepayAtCancel=True,
        )
        oid = self.submit(placed)["id"]
        initial = self.item(oid)["reductionTerms"]
        self.assertEqual((initial["reserve"], initial["borrowed"]), ("200", "170"))
        change = self.submit(self.reduce_body(oid, "working", ".05"))
        self.assertEqual(
            (change["released"], change["repaid"], change["available"]),
            ("100", "70", "30"),
        )
        moves = self.f.api("/wallets/history?wallet=margin:ETH&asset=USDT", self.a)[
            "items"
        ]
        links = [
            m
            for m in moves
            if m.get("listReduction") == {"order": oid, "revision": change["revision"]}
        ]
        self.assertEqual({m["reason"] for m in links}, {"改单退回多余冻结", "逐仓还款"})
        self.assertTrue(change["repayment"])
        self.assertEqual(self.wallet(self.a, "margin:ETH", field="held"), 100)
        self.order(self.b, "sell", ".05", 2000)
        self.assertEqual(self.item(oid)["actual"], "0.02")
        self.audit_lists(1)

    def test_sell_working_releases_base_and_keeps_the_buy_back_quantity(self):
        self.credit(self.a, ".2", native=True)
        self.move(self.a, "spot", ".2", "ETH")
        follow = dict(
            sizing="fixed",
            quantity=".05",
            stopLoss=lists.leg("limit", 2350, 2300, "IOC"),
        )
        oid = self.submit(self.body(follow, side="sell"))["id"]
        self.order(self.c, "buy", ".03", 2000)
        change = self.submit(self.reduce_body(oid, "working", ".03"))
        self.assertEqual(
            (change["released"], change["asset"], change["before"]["filled"]),
            ("0.04", "ETH", "0.03"),
        )
        self.submit(self.reduce_body(oid, "pending", ".02"))
        self.order(self.c, "buy", ".03", 2000)
        q = self.item(oid)
        self.assertEqual(
            (q["actual"], q["specified"], q["working"]["quantity"]),
            ("0.02", "0.02", "0.06"),
        )
        self.audit_lists(1)

    def test_detect_missing_receipts_and_changed_amount(self):
        oid = self.submit(self.body(lists.pending("fixed")))["id"]
        entry = self.submit(self.reduce_body(oid, "pending", ".05"))
        self.audit_lists(1)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE spot_list_reductions SET next_size=4000000 WHERE seq=?",
                (entry["revision"],),
            )
        self.assertGreater(
            self.f.api("/fees/audit", self.admin)["orderLists"]["mismatches"], 0
        )
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "DELETE FROM spot_list_reductions WHERE seq=?", (entry["revision"],)
            )
        self.assertGreater(
            self.f.api("/fees/audit", self.admin)["orderLists"]["mismatches"], 0
        )
