"""Atomic multi-lot perpetual reductions. Private per-test signed ledgers with external maker orders."""

import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from decimal import Decimal as D

import test_perp_bnb_fees as bnb
import test_trade_commissions as fees
from native_fixture import NativeFixture
from test_c2c_incoming import second_service
from test_ledger_recovery import command as audit_copy
from test_platform import PlatformCase

ROOT = "/positions/reduce"


def command(q):
    return dict(
        kind="position_reduce",
        symbol=q["terms"]["request"]["symbol"],
        stamp=q["stamp"],
        terms=q["terms"],
    )


class GroupReduce(PlatformCase):
    setUpClass = classmethod(lambda cls: None)
    trader = fees.TradingCommissions.trader
    sql = fees.TradingCommissions.sql
    publish = fees.TradingCommissions.publish
    policy = fees.TradingCommissions.policy

    def setUp(self):
        fees.TradingCommissions.setUp(self)
        self.a, self.uid = self.trader("original-long", 2000, wallet="futures")
        self.b, self.peer = self.trader("original-short", 2000, wallet="futures")
        self.m, _ = self.trader("outside-maker", 4000, wallet="futures")
        self.wait_for(
            lambda: (self.f.api("/market?venue=perp&symbol=SOL")["mark"] or {}).get(
                "fresh"
            )
        )

    def order_at(self, owner, side, q=1, p=100, **kw):
        return self.order(
            owner, side, q, p, sym="SOL", venue="perp", leverage=10, **kw
        )["id"]

    def start(self, q=1):
        self.order_at(self.a, "buy", q)
        self.order_at(self.b, "sell", q)
        self.lot = self.sql(
            "SELECT id FROM contracts WHERE buyer=? AND symbol='SOL' ORDER BY rowid DESC LIMIT 1",
            (self.uid,),
        )[0][0]
        return self.lot

    def preview(self, who=None, want=200, **kw):
        args = dict(symbol="SOL", direction="long", allocation="oldest", bandBps=100)
        if "quantity" not in kw:
            args["percent"] = 100
        return self.f.api(ROOT + "/preview", who or self.a, {**args, **kw}, want=want)

    def groups(self, who=None):
        return {
            (i["symbol"], i["direction"]): i
            for i in self.f.api(ROOT + "/groups", who or self.a)["items"]
        }

    def submit(self, q, who=None, nonce=None, want=200, server=None):
        return (server or self.f).api(
            "/command", who or self.a, command(q), nonce or uuid.uuid4().hex, want=want
        )

    def snapshot(self):
        return [
            self.sql("SELECT * FROM " + table + " ORDER BY 1,2")
            for table in [
                "wallets",
                "orders",
                "contracts",
                "fills",
                "movements",
                "perp_close_receipts",
                "position_reductions",
                "position_reduce_orders",
                "trade_fill_fees",
                "vip_entries",
                "xlan_settlements",
                "exit_plans",
                "depth_books",
            ]
        ]

    def audit(self, n):
        report = self.f.api("/staff/ledger/audit", self.admin)
        self.assertEqual(
            (report["positionReductions"], report["mismatches"]), (n, 0), report
        )
        for k in [
            "audit-wallets",
            "audit-perp-closes",
            "audit-trade-fees",
            "audit-support",
            "audit-funding",
            "audit-order-limits",
        ]:
            self.f.cli(k)

    def test_scope_ticket_privacy_and_abandon_before_delivery(self):
        self.start()
        self.order_at(self.m, "buy", 2)
        q = self.preview()
        nonce = uuid.uuid4().hex
        closed = self.f.api(ROOT + "/resolve", self.a, command(q), nonce)
        self.assertEqual(closed["status"], "abandoned")
        self.submit(q, nonce=nonce, want=(409, 422))
        nonce = uuid.uuid4().hex
        q = self.preview()
        r = self.submit(q, nonce=nonce)
        self.assertEqual(
            self.f.api(ROOT + "/resolve", self.a, command(q), nonce)["item"], r
        )
        self.assertEqual(
            self.f.api(ROOT + "?reference=" + r["id"], self.b)["items"], []
        )
        self.f.api(ROOT + "?uid=" + self.uid, self.b, want=422)
        for token in (self.agent, self.a):
            self.f.api(ROOT + "?scope=platform", token, want=403)
        self.assertEqual(
            self.f.api(ROOT + "?scope=platform&uid=" + self.uid, self.admin)["items"][
                0
            ]["id"],
            r["id"],
        )
        ref = dict(type="position_reduce", id=r["id"])
        self.f.cmd(self.b, "ticket", receipt=ref, body="其他账户的持仓", want=422)
        ticket = self.f.cmd(self.a, "ticket", receipt=ref, body="请核对减仓成交")["id"]
        path = "/tickets/" + ticket + "/messages"
        self.assertIsNone(self.f.api(path, self.agent)["caseReceipt"])
        self.f.cmd(self.agent, "claim_ticket", id=ticket)
        card = self.f.api(path, self.agent)["caseReceipt"]["current"]
        self.assertEqual(
            (card["amount"], card["average"], card["positions"]), ("1", "100", 1)
        )
        self.assertFalse(
            {
                "terms",
                "before",
                "freeBefore",
                "heldBefore",
                "lines",
                "orders",
                "owner",
                "revision",
            }
            & card.keys()
        )
        self.assertEqual(
            self.f.api("/tickets/records?type=position_reduce", self.a)["items"][0][
                "key"
            ],
            ref,
        )
        self.audit(1)

    # Competing Rust processes share the ledger and command journal.
    def test_signed_retries_two_processes_and_other_quote(self):
        self.start()
        self.order_at(self.m, "buy", 2)
        first = self.preview()
        duplicate = self.preview()
        key = uuid.uuid4().hex
        with second_service(self.f) as other, ThreadPoolExecutor(6) as pool:
            results = list(
                pool.map(
                    lambda n: self.submit(
                        first, server=[self.f, other][n % 2], nonce=key
                    ),
                    range(6),
                )
            )
        self.assertTrue(all(x == results[0] for x in results))
        self.assertEqual(self.sql("SELECT COUNT(*) FROM position_reductions"), [(1,)])
        self.submit(duplicate, want=422)
        self.assertEqual(self.groups(), {})
        self.audit(1)

    def test_changed_price_fee_wallet_and_freeze_reject_stale_review(self):
        self.start()
        first = self.order_at(self.m, "buy", 2, 100)
        q = self.preview()
        self.f.cmd(self.m, "cancel_order", id=first)
        self.order_at(self.m, "buy", 2, 99)
        before = self.snapshot()
        self.submit(q, want=422)
        self.assertEqual(self.snapshot(), before)
        q = self.preview()
        self.publish(0, 100, "perp", "SOL")
        self.submit(q, want=422)
        q = self.preview()
        self.move(self.a, "funding", 10, source="futures")
        self.submit(q, want=422)
        q = self.preview()
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="减仓确认期间冻结测试",
        )
        self.preview(want=(403, 422))
        self.submit(q, want=(403, 422))
        self.assertEqual(
            self.sql("SELECT state FROM contracts WHERE id=?", (self.lot,)), [("open",)]
        )
        self.audit(0)

    def test_locked_evidence_and_independent_backup_mismatch_rejection(self):
        self.start()
        self.order_at(self.m, "buy", 2)
        self.submit(self.preview())
        self.audit(1)
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("UPDATE position_reduce_orders SET ordinal=ordinal+1")
        for k, sql in enumerate(
            [
                "UPDATE position_reduce_orders SET ordinal=ordinal+1",
                "UPDATE position_reductions SET quantity=quantity+1",
                "UPDATE commands SET fingerprint='missing' WHERE nonce IN (SELECT nonce FROM position_reductions)",
                "UPDATE position_reductions SET receipt=json_set(receipt,'$.terms.total.margin','77')",
                "DELETE FROM position_reduce_orders",
                "DROP TABLE position_reductions",
            ]
        ):
            path = self.f.path / f"reduction-{k}.sqlite3"
            with (
                closing(sqlite3.connect(self.f.db)) as src,
                closing(sqlite3.connect(path)) as db,
                db,
            ):
                src.backup(db)
                for t in [
                    "reduction_order_fixed",
                    "reduction_fixed",
                    "reduction_order_keep",
                ]:
                    db.execute("DROP TRIGGER " + t)
                db.execute(sql)
            audit_copy(self.f, "audit-wallets", db=path, ok=False)

    def test_live_mark_inside_original_band_still_rechecks_each_fill(self):
        self.start(2)
        self.order_at(self.m, "buy", 1, 100)
        self.order_at(self.m, "buy", 1, 99)
        q = self.preview()
        self.assertEqual(q["terms"]["low"], "99")
        self.f.perp_prices["SOL"] = "100.1"
        self.wait_for(
            lambda: (
                self.f.api("/market?venue=perp&symbol=SOL")["mark"]["price"] == "100.1"
            ),
            30,
        )
        before = self.snapshot()
        self.submit(q, want=422)
        self.assertEqual(before, self.snapshot())
        self.assertEqual(
            self.sql("SELECT state FROM contracts WHERE id=?", (self.lot,)), [("open",)]
        )
        self.audit(0)

    def test_reduction_futures_bnb_does_not_double_deduct_usdt(self):
        self.node = NativeFixture(self.f)
        self.addCleanup(self.node.close)
        bnb.FuturesBnbFees.bnb(self, self.a, self.uid)
        self.start()
        self.start()
        self.publish(0, 1000, "perp", "SOL")
        bnb.FuturesBnbFees.setting(self, self.a)
        self.wait_for(
            lambda: (self.f.api("/market?venue=spot&symbol=BNB")["mark"] or {}).get(
                "fresh"
            )
        )
        self.order_at(self.m, "buy", 2)
        q = self.preview()
        a, b = [l["close"] for l in q["terms"]["lines"]]
        self.assertEqual((a["fee"], b["fee"]), ("0", "0"))
        paid = D(a["bnbFee"]) + D(b["bnbFee"])
        self.assertGreater(paid, 0)
        self.submit(q)
        self.assertEqual(self.wallet(self.a, "futures"), 2000)
        self.assertEqual(self.wallet(self.a, "futures", "BNB"), 1 - paid)
        self.audit(1)

    # Direction-specific inventory and pending orders share the base matching path.
    def test_partial_preserves_orders_opposite_side_and_other_symbol(self):
        first = self.start(1)
        second = self.start(2)
        self.order_at(self.a, "sell")
        self.order_at(self.b, "buy")
        self.order(self.a, "buy", ".1", 2000, venue="perp", leverage=5)
        self.order(self.b, "sell", ".1", 2000, venue="perp", leverage=5)
        locked = self.order_at(
            self.a, "sell", ".4", 104, intent="close", contract=first
        )
        g = self.groups()
        self.assertEqual(len(g), 3)
        position = g["SOL", "long"]
        self.assertEqual(
            [
                position[k]
                for k in [
                    "quantity",
                    "locked",
                    "available",
                    "positions",
                    "average",
                    "margin",
                ]
            ],
            ["3", "0.4", "2.6", 2, "100", "30"],
        )
        self.order_at(self.m, "buy", 3)
        before = self.snapshot()
        q = self.preview(percent=50)
        self.assertEqual(self.snapshot(), before)
        t = q["terms"]
        self.assertEqual(
            (t["net"], t["quantity"], t["remaining"]), ("13", "1.3", "1.7")
        )
        self.assertEqual(
            [(l["contract"], l["quantity"]) for l in t["lines"]],
            [(first, "0.6"), (second, "0.7")],
        )
        r = self.submit(q)
        after = self.groups()
        self.assertEqual(after["SOL", "long"]["available"], "1.3")
        for key in [("ETH", "long"), ("SOL", "short")]:
            self.assertEqual(g[key]["quantity"], after[key]["quantity"])
        self.assertEqual(
            self.sql("select state,remaining from orders where id=?", (locked,)),
            [("open", 40000000)],
        )
        for order in r["orders"]:
            self.assertEqual(
                self.f.api("/orders/receipt?order=" + order, self.a)["detail"][
                    "reduction"
                ],
                r["id"],
            )
        for ref in [first, second, r["id"], *r["orders"]]:
            self.assertEqual(
                self.f.api(ROOT + "?reference=" + ref, self.a)["items"][0]["id"],
                r["id"],
            )
        self.submit(self.preview())
        self.assertEqual(self.groups()["SOL", "long"]["available"], "0")
        self.preview(want=422)
        self.f.cmd(self.a, "cancel_order", id=locked)
        self.submit(self.preview())
        self.assertNotIn(("SOL", "long"), self.groups())
        page = self.f.api(ROOT + "?direction=long&symbol=SOL&limit=1", self.a)
        self.assertEqual(
            len(self.f.api(ROOT + "?before=" + page["next"], self.a)["items"]), 2
        )
        self.audit(3)

    def test_rounding_fees_across_fill_levels_and_newest(self):
        lots = [self.start(n) for n in [1, 2, 3]]
        self.publish(0, 1000, "perp", "SOL")
        self.f.cmd(self.a, "set_xlan_mode", mode="earn", expected="0")
        self.order_at(self.m, "buy", ".2", 101)
        self.order_at(self.m, "buy", 6, 100)
        q = self.preview(quantity="1.0001", allocation="proportional")
        t = q["terms"]
        self.assertEqual(
            [l["quantity"] for l in t["lines"]], ["0.1667", "0.3334", "0.5"]
        )
        self.assertEqual(t["total"]["count"], 4)
        self.assertEqual(t["total"]["pnl"], "0.2")
        self.assertEqual(t["total"]["fee"], "0.10021")
        self.assertGreater(D(t["total"]["xlanDelta"]), 0)
        funds = self.wallet(self.a, "futures")
        self.submit(q)
        self.assertEqual(self.wallet(self.a, "futures"), funds + D(t["net"]))
        self.assertEqual(self.wallet(self.a, asset="XLAN"), D(t["total"]["xlanDelta"]))
        q = self.preview(quantity="2.6", allocation="newest")
        self.assertEqual([l["contract"] for l in q["terms"]["lines"]], lots[:0:-1])
        self.submit(q)
        self.audit(2)

    def test_short_own_maker_ignored_partial_depth_and_rollback(self):
        for _ in range(2):
            self.start()
        who = self.b
        own = self.order_at(who, "sell", 2, 99)

        def quote(want=200):
            return self.preview(who, direction="short", want=want)

        quote(422)
        self.order_at(self.m, "sell", 1, 100)
        before = self.snapshot()
        quote(422)
        self.assertEqual(self.snapshot(), before)
        self.order_at(self.m, "sell", 1, 101)
        q = quote()
        self.assertEqual(q["terms"]["total"]["pnl"], "-1")
        self.sql(
            "CREATE TRIGGER fail_after_legs BEFORE INSERT ON position_reduce_orders WHEN NEW.ordinal=1 BEGIN SELECT RAISE(ABORT,'test'); END"
        )
        before = self.snapshot()
        key = uuid.uuid4().hex
        self.submit(q, who, nonce=key, want=500)
        self.assertEqual(self.snapshot(), before)
        self.sql("DROP TRIGGER fail_after_legs")
        self.submit(q, who, nonce=key)
        self.assertEqual(
            self.sql("select state,remaining from orders where id=?", (own,)),
            [("open", 200000000)],
        )
        self.audit(1)

    def test_guards_and_cooling_permit_reduce_without_opening(self):
        self.start()
        self.order_at(self.m, "buy")
        self.f.api(ROOT, want=401)
        for who in (self.admin, self.agent, self.m):
            self.preview(who, want=422)
        for args in [
            dict(direction="buy"),
            dict(quantity="1.0001"),
            dict(quantity="0.00001"),
            dict(quantity="1", percent=75),
            dict(percent=0),
            dict(percent=101),
            dict(percent=25.1),
            dict(allocation="bad"),
            dict(bandBps=999),
            dict(contract=self.lot),
        ]:
            self.preview(want=422, **args)
        old = self.preview()
        fake = deepcopy(old)
        fake["terms"]["lines"][0]["quantity"] = "0.1"
        self.submit(fake, want=422)
        self.submit(old, self.b, want=422)
        self.f.cmd(
            self.a,
            "position_exit",
            symbol="SOL",
            contract=self.lot,
            workingType="mark",
            sizeMode="all",
            takeProfit={"trigger": "104", "execution": "market"},
            stopLoss={"trigger": "98", "execution": "market"},
        )
        state = self.f.api("/positions/guard?contract=" + self.lot, self.a)
        self.f.cmd(
            self.a,
            "position_guard",
            contract=self.lot,
            mode="auto",
            cap="15",
            keepFree="5",
            stamp=state["policy"]["stamp"],
        )
        self.submit(old, want=422)
        cold = self.f.api(
            "/trading/cooling/preview", self.a, dict(market="futures", days=3)
        )
        self.f.cmd(self.a, "trade_cooling", terms=cold["terms"], stamp=cold["stamp"])
        self.order(self.a, "buy", 1, 100, sym="SOL", venue="perp", leverage=5, want=403)
        q = self.preview(percent=25)
        l = q["terms"]["lines"][0]
        self.assertEqual((l["guard"], l["stops"]), ("auto", 1))
        self.submit(q)
        self.assertEqual(
            self.sql("select state from exit_plans where uid=?", (self.uid,)),
            [("armed",)],
        )
        self.submit(self.preview())
        self.assertEqual(
            self.sql("select state from exit_plans where uid=?", (self.uid,)),
            [("expired",)],
        )
        self.audit(2)

    # Maker and taker both reduce the same symbol, but their orders can be in
    # different lot order. Matching must not re-pair an unintended passive leg.
    def test_both_sides_close_different_priority_preserving_resting_order(self):
        older = self.start()
        newer = self.start(2)
        resting = self.order_at(
            self.a, "sell", ".4", 104, intent="close", contract=older
        )
        late = self.order_at(self.b, "buy", 2, 100, intent="close", contract=newer)
        early = self.order_at(self.b, "buy", 1, 100, intent="close", contract=older)
        t = self.submit(self.preview(percent=50, allocation="proportional"))["terms"]
        self.assertEqual([l["quantity"] for l in t["lines"]], ["0.3", "1"])
        for order, left in [(late, 100000000), (early, 70000000), (resting, 40000000)]:
            self.assertEqual(
                self.sql("SELECT remaining,state FROM orders WHERE id=?", (order,)),
                [(left, "open")],
            )
        self.assertEqual(self.groups()["SOL", "long"]["available"], "1.3")
        self.assertEqual(self.groups(self.b)["SOL", "short"]["available"], "0")
        self.f.cmd(self.a, "cancel_order", id=resting)
        self.submit(self.preview(allocation="newest"))
        self.assertEqual((self.groups(), self.groups(self.b)), ({}, {}))
        self.audit(2)

    def test_incompatible_maker_cannot_steal_other_lot(self):
        self.start()
        second = self.start()
        maker = self.order_at(self.b, "buy", 1, 101, intent="close", contract=second)
        before = self.snapshot()
        self.preview(quantity="1", want=422)
        self.assertEqual(before, self.snapshot())
        self.order_at(self.m, "buy", 1, 100)
        self.assertEqual(
            self.submit(self.preview(quantity="1"))["terms"]["total"]["average"], "100"
        )
        self.assertEqual(
            self.sql("SELECT state,remaining FROM orders WHERE id=?", (maker,)),
            [("open", 100000000)],
        )
        self.assertEqual(
            self.sql("SELECT state,quantity FROM contracts WHERE id=?", (second,)),
            [("open", 100000000)],
        )
        self.audit(1)

    def test_32_children_and_64_fills_boundary_no_side_effects(self):
        self.order_at(self.a, "buy", 33)
        for _ in range(33):
            self.order_at(self.b, "sell")
        for _ in range(64):
            self.order_at(self.m, "buy", ".5")
        self.order_at(self.m, "buy", 1)
        before = self.snapshot()
        self.assertIn("32", self.preview(want=422)["error"])
        self.assertEqual(self.snapshot(), before)
        q = self.preview(quantity="32")
        self.assertEqual(
            (len(q["terms"]["lines"]), q["terms"]["total"]["count"]), (32, 64)
        )
        r = self.submit(q)
        self.assertEqual(len(r["orders"]), 32)
        self.assertEqual(self.groups()["SOL", "long"]["quantity"], "1")
        self.audit(1)

    def test_last_fill_over_cap_never_commits_a_partial_batch(self):
        self.start(32)
        self.start(33)
        for _ in range(65):
            self.order_at(self.m, "buy")
        before = self.snapshot()
        self.assertIn("64", self.preview(want=422)["error"])
        self.assertEqual(self.snapshot(), before)
        self.audit(0)
