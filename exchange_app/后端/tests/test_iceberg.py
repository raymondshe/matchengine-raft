"""Exercise the visible book, actual matches, private reports and wallet audit together."""

import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D

from fixture import Instance
from test_c2c_incoming import second_service
from test_chart_stream import ChartSocket
from test_ledger_recovery import command
from test_platform import PlatformCase
from test_quote_market import ticket


def ice(**kw):
    return {
        "kind": "iceberg_order",
        "venue": "spot",
        "symbol": "ETH",
        "wallet": "spot",
        "type": "limit",
        "side": "sell",
        "price": "2000",
        "quantity": "0.235",
        "icebergQty": "0.05",
    } | kw


class Icebergs(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = f = Instance().__enter__()
        self.addCleanup(f.__exit__, None, None, None)
        self.admin = f.api("/login", data=f.staff["平台管理员"])["token"]
        self.support = f.api("/login", data=f.staff["客服坐席"])["token"]
        self.s, self.sid, self.sc = self.user("ice-seller")
        self.b, self.bid, self.bc = self.user("ice-buyer")
        self.credit(self.s, 2, native=True)
        self.move(self.s, "spot", 2, "ETH")
        self.credit(self.b, 5000)
        self.move(self.b, "spot", 3500)
        self.move(self.b, "margin:ETH", 1500)

    def book(self, key="asks", step=""):
        return self.f.api("/depth?source=venue-spot&symbol=ETHUSDT" + step)[key]

    def send(self, t=None, nonce=None, want=200, **extra):
        return self.f.api(
            "/command", t or self.s, ice(**extra), nonce or uuid.uuid4().hex, want=want
        )

    def detail(self, id, t=None, want=200):
        r = self.f.api("/orders/receipt?order=" + id, t or self.s, want=want)
        return r.get("detail")

    def dbrows(self, sql):
        with closing(sqlite3.connect(self.f.db)) as db:
            return db.execute(sql).fetchall()

    def check(self, count, events):
        r = command(self.f, "audit-wallets")
        self.assertEqual(
            (r["mismatches"], r["icebergOrders"], r["icebergRefills"]),
            (0, count, events),
        )

    def test_visible_only_reserved_total_and_requeued_behind_existing_peers(self):
        third, _, _ = self.user("other-seller")
        self.credit(third, 1, native=True)
        self.move(third, "spot", 1, "ETH")
        with closing(ChartSocket(self.f.base, depth=True)) as ws:
            self.assertEqual(ws.next("snapshot")["asks"], [])
            ack = self.send()
            oid = ack["id"]
            self.assertEqual(ws.next("snapshot")["asks"], [["2000", "0.05"]])
        self.assertEqual(
            ack["iceberg"],
            {
                "icebergQty": "0.05",
                "parts": 5,
                "part": 1,
                "visibleQty": "0.05",
                "hiddenQty": "0.185",
            },
        )
        self.assertEqual(self.wallet(self.s, "spot", "ETH", "held"), D(".235"))
        self.assertEqual(self.book(step="&step=100"), [["2000", "0.05"]])
        snap = self.f.api("/market?venue=spot&symbol=ETH")
        self.assertEqual(snap["book"]["sell"][0]["quantity"], "0.05")
        self.assertEqual(snap["rules"]["icebergParts"], 10)
        self.detail(oid, self.b, 422)
        peer = self.order(third, "sell", ".03", 2000)["id"]
        self.order(self.b, "buy", ".02", 2000)
        self.assertEqual(self.book(), [["2000", "0.06"]])
        self.order(self.b, "buy", ".07", 2000)
        self.assertEqual(
            self.dbrows("SELECT sell,quantity FROM fills ORDER BY seq"),
            [(oid, 2000000), (oid, 3000000), (peer, 3000000), (oid, 1000000)],
        )
        self.assertEqual(self.book(), [["2000", "0.04"]])
        self.assertEqual(self.detail(oid)["iceberg"]["refills"][0]["fill"], "2")
        self.check(1, 1)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.book(), [["2000", "0.04"]])
        self.order(self.b, "buy", ".14", 2000)
        self.assertEqual(self.book(), [["2000", "0.035"]])
        self.assertEqual(self.detail(oid)["iceberg"]["hiddenQty"], "0")
        self.order(self.b, "buy", ".035", 2000)
        self.assertEqual(self.book(), [])
        self.assertEqual(self.wallet(self.s, "spot"), 470)
        self.assertEqual(self.detail(oid)["state"], "filled")
        self.check(1, 4)

    def test_fok_rollback_and_success_consume_hidden_portions(self):
        oid = self.send()["id"]
        self.assertEqual(
            self.order(self.b, "buy", ".25", 2000, timeInForce="FOK")["filled"], "0"
        )
        self.assertEqual(self.book(), [["2000", "0.05"]])
        self.assertEqual(self.wallet(self.b, "spot"), 3500)
        self.assertEqual(self.detail(oid)["iceberg"]["refills"], [])
        self.check(1, 0)
        self.assertEqual(
            self.order(self.b, "buy", ".235", 2000, timeInForce="FOK")["filled"],
            "0.235",
        )
        self.assertEqual(
            self.dbrows("SELECT quantity FROM fills ORDER BY seq"),
            [(5000000,)] * 4 + [(3500000,)],
        )
        self.check(1, 4)

    def test_signature_replay_conflicting_terms_and_cancel(self):
        nonce = uuid.uuid4().hex
        with second_service(self.f) as other, ThreadPoolExecutor(6) as pool:
            rows = list(
                pool.map(
                    lambda n: (other if n % 2 else self.f).api(
                        "/command", self.s, ice(), nonce
                    ),
                    range(6),
                )
            )
        self.assertTrue(all(x == rows[0] for x in rows))
        self.send(nonce=nonce, icebergQty="0.04", want=422)
        oid = rows[0]["id"]
        self.order(self.b, "buy", ".064", 2000)
        self.assertEqual(self.send(nonce=nonce), rows[0])
        d = self.detail(oid)
        self.f.cmd(
            self.s,
            "amend_order",
            id=oid,
            price="2001",
            remaining="0.12",
            wallet="spot",
            venue="spot",
            symbol="ETH",
            expected={k: d[k] for k in ("price", "quantity", "remaining", "revision")},
            want=422,
        )
        self.f.cmd(self.s, "cancel_order", id=oid)
        self.assertEqual(self.wallet(self.s, "spot", "ETH"), D("1.936"))
        self.assertEqual(self.wallet(self.s, "spot", "ETH", "held"), 0)
        self.assertEqual(self.book(), [])
        self.assertEqual(self.detail(oid)["iceberg"]["visibleQty"], "0")
        self.check(1, 1)

    def test_counterparty_and_same_price_round_robin(self):
        x = self.send(quantity=".12")["id"]
        y = self.send(quantity=".12")["id"]
        z = self.send(self.b, side="buy", quantity=".232", icebergQty=".04")["id"]
        actual = self.dbrows("SELECT sell,quantity FROM fills ORDER BY seq")
        self.assertEqual(
            actual,
            [
                (x, 4000000),
                (x, 1000000),
                (y, 3000000),
                (y, 2000000),
                (x, 2000000),
                (x, 3000000),
                (y, 1000000),
                (y, 4000000),
                (x, 2000000),
                (y, 1200000),
            ],
        )
        self.assertEqual(sum(q for _, q in actual), 23200000)
        self.assertTrue(all(0 < q <= 4000000 for _, q in actual))
        self.assertEqual(self.detail(z, self.b)["iceberg"]["parts"], 6)
        self.assertEqual(self.book(), [["2000", "0.008"]])
        self.check(3, 9)

    def test_invalid_orders_never_become_regular_public_limits(self):
        for p in (
            {"icebergQty": "0"},
            {"icebergQty": ""},
            {"icebergQty": ".235"},
            {"icebergQty": ".02"},
            {"icebergQty": ".12345"},
            {"icebergQty": ".002", "quantity": ".01"},
            {"type": "market"},
            {"timeInForce": "FOK"},
            {"timeInForce": "IOC"},
            {"kind": "order"},
            {"venue": "perp", "wallet": "futures"},
            {"followUp": {}},
        ):
            with self.subTest(p=p):
                self.send(want=422, **p)
        self.assertEqual(self.book(), [])
        self.assertEqual(self.wallet(self.s, "spot", "ETH"), 2)
        self.check(0, 0)

    def test_margin_buy_with_tail_and_freeze_cancels_entire_remainder(self):
        oid = self.send(self.b, side="buy", wallet="margin:ETH", type="limit_maker")[
            "id"
        ]
        self.assertEqual(self.wallet(self.b, "margin:ETH", "USDT", "held"), 470)
        self.assertEqual(self.book("bids"), [["2000", "0.05"]])
        self.send(type="limit_maker", want=422)
        self.order(self.s, "sell", ".115", 2000)
        self.assertEqual(self.wallet(self.b, "margin:ETH", "ETH"), D(".115"))
        self.assertEqual(self.wallet(self.b, "margin:ETH", "USDT", "held"), 240)
        self.assertEqual(self.book("bids"), [["2000", "0.035"]])
        self.check(1, 2)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.bid,
            field="frozen",
            value=True,
            reason="冰山逐仓冻结测试",
        )
        self.assertEqual(self.book("bids"), [])
        self.assertEqual(self.wallet(self.b, "margin:ETH", "USDT", "held"), 0)
        self.assertEqual(self.wallet(self.b, "margin:ETH"), 1270)
        self.assertEqual(self.detail(oid, self.b)["state"], "cancelled")
        self.check(1, 2)

    def test_decrement_has_no_fills_and_replenishes_only_the_live_segment(self):
        oid = self.send()["id"]
        self.credit(self.s, 600)
        self.move(self.s, "spot", 600)
        self.order(self.s, "buy", ".12", 2000, selfTradePreventionMode="DECREMENT")
        d = self.detail(oid)
        self.assertEqual((d["filled"], d["preventedQuantity"]), ("0", "0.12"))
        self.assertEqual(self.book(), [["2000", "0.03"]])
        self.assertEqual(d["iceberg"]["part"], 3)
        self.assertEqual(d["iceberg"]["refills"][0]["prevention"], "1")
        self.order(self.b, "buy", ".04", 2000)
        self.assertEqual(self.book(), [["2000", "0.04"]])
        self.check(1, 2)
        self.f.cli("audit-self-trades")

    def test_market_quote_never_discloses_hidden_depth_and_receipt_is_private(self):
        oid = self.send()["id"]
        t = ticket(cash="370")
        q = self.f.api("/orders/quote-market", self.b, t)
        self.assertEqual(q["base"], "0.05")
        self.assertEqual(q["gross"], "100")
        proof = {"type": "order", "id": oid}
        self.f.api("/tickets/receipt", self.b, proof, want=422)
        tid = self.f.cmd(self.s, "ticket", receipt=proof, body="请查冰山订单")["id"]
        path = "/tickets/" + tid + "/messages"
        self.assertIsNone(self.f.api(path, self.support)["caseReceipt"])
        self.f.cmd(self.support, "claim_ticket", id=tid)
        r = self.f.cmd(self.b, "order", **t)
        self.assertEqual(r["filled"], "0.185")
        self.assertEqual(self.book(), [["2000", "0.015"]])
        report = self.f.api(path, self.support)["caseReceipt"]
        self.assertEqual(report["current"]["iceberg"]["part"], 4)
        self.assertEqual(report["current"]["iceberg"]["visibleQty"], "0.015")
        self.f.cli("audit-support")
        self.check(1, 3)

    def test_replenishment_failure_rolls_back_entire_market_order(self):
        oid = self.send()["id"]
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "CREATE TRIGGER fail_once BEFORE INSERT ON iceberg_refills WHEN NEW.part=4 BEGIN SELECT RAISE(ABORT,'test refill rollback'); END"
            )
        key = uuid.uuid4().hex
        self.order(self.b, "buy", ".2", 2000, nonce=key, want=500)
        self.assertEqual(self.detail(oid)["remaining"], "0.235")
        self.assertEqual(self.wallet(self.b, "spot"), 3500)
        self.assertEqual(self.book(), [["2000", "0.05"]])
        self.assertEqual(self.dbrows("SELECT count(*) FROM fills"), [(0,)])
        self.check(1, 0)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER fail_once")
        self.order(self.b, "buy", ".2", 2000, nonce=key)
        self.check(1, 4)

    def test_offline_reconciliation_catches_hidden_depth_and_changed_refill(self):
        self.send()
        self.order(self.b, "buy", ".125", 2000)
        self.check(1, 2)
        for n, statement in enumerate(
            [
                "UPDATE depth_levels SET atoms=atoms+10000",
                "DROP TRIGGER iceberg_refill_fixed;UPDATE iceberg_refills SET visible=visible-100 WHERE part=2",
                "DROP TRIGGER iceberg_refill_keep;DELETE FROM iceberg_refills WHERE part=2",
            ]
        ):
            target = self.f.path / ("ice-invalid-" + str(n) + ".db")
            with (
                closing(sqlite3.connect(self.f.db)) as live,
                closing(sqlite3.connect(target)) as copy,
                copy,
            ):
                live.backup(copy)
                copy.executescript(statement)
            command(self.f, "audit-wallets", db=target, ok=False)

    def test_owned_and_admin_filters_never_leak_order_existence(self):
        path = "/orders/iceberg"
        first = self.send()["id"]
        second = self.send(price="2001")["id"]
        self.f.cmd(self.s, "cancel_order", id=first)
        third = self.send(self.b, side="buy", wallet="margin", price="1990")["id"]
        self.f.api(path, want=401)
        self.f.api(path, self.support, want=403)
        self.f.api(path + "?scope=platform", self.b, want=403)
        self.f.api(path + "?scope=platform", self.support, want=403)
        self.f.api(path + "?uid=" + self.sid, self.b, want=403)
        self.assertEqual(self.f.api(path + "?id=" + first, self.b)["items"], [])
        self.f.api(path + "?limit=41", self.s, want=422)
        self.f.api(path + "?market=futures", self.s, want=422)
        q = self.f.api(path + "?limit=1", self.s)
        self.assertEqual(q["items"][0]["id"], second)
        self.assertEqual(
            self.f.api(path + "?before=" + q["next"], self.s)["items"][0]["id"], first
        )
        for opt, found in (
            ("market=spot&symbol=ETH", [second, first]),
            ("market=margin", [third]),
            ("state=ended", [first]),
            ("state=open&uid=" + self.sid, [second]),
        ):
            page = self.f.api(path + "?scope=platform&" + opt, self.admin)
            self.assertEqual([x["id"] for x in page["items"]], found)
            self.assertEqual(page["reader"], self.me(self.admin)["user"]["id"])
        current = self.me(self.b)["orders"][0]
        self.assertEqual(
            (current["iceberg_qty"], current["book_left"], current["reserve"]),
            ("0.05", "0.05", "467.65"),
        )
        self.assertNotIn("iceberg_turn", current)
        self.check(3, 0)

    def test_borrow_partial_short_cancel_unused_credit_and_auto_repay(self):
        self.credit(self.admin, 1, native=True)
        self.f.cmd(self.admin, "fund_pool", asset="ETH", quantity="1")
        self.move(self.s, "margin:ETH", 1, "ETH", source="spot")

        def eth():
            return self.me(self.b)["marginAccount"]["assets"]["ETH"]

        oid = self.send(
            self.b, wallet="margin", sideEffectType="MARGIN_BUY", maxBorrow="0.235"
        )["id"]
        self.assertEqual(eth()["principal"], "0.235")
        self.credit(self.s, 500)
        self.move(self.s, "spot", 500)
        self.order(self.s, "buy", ".1", 2000)
        self.f.cmd(self.b, "cancel_order", id=oid)
        self.assertEqual(eth()["principal"], "0.1")
        self.send(
            self.b,
            wallet="margin",
            side="buy",
            quantity="0.1001",
            icebergQty="0.05",
            price="1950",
            sideEffectType="AUTO_REPAY",
        )
        self.order(self.s, "sell", ".1001", 1950)
        self.assertEqual(eth()["owed"], "0")
        self.check(2, 4)
        self.f.cli("audit-isolated-margin")

    def test_percentage_reserve_and_bulk_cancellation(self):
        terms = {
            "symbol": "ETH",
            "venue": "spot",
            "wallet": "spot",
            "side": "buy",
            "type": "limit",
            "price": "2000",
            "unit": "base",
            "percent": 20,
            "leverage": 1,
        }
        q = self.f.api("/orders/balance-size", self.b, terms)
        update = ice(
            kind="balance_order",
            orderKind="iceberg_order",
            side="buy",
            quantity=q["input"],
            feeRevision=q["feeRevision"],
            balanceLimit={"percent": 20, "asset": q["asset"], "amount": q["limit"]},
        )
        r = self.f.api("/command", self.b, update, uuid.uuid4().hex)
        self.assertEqual((r["remaining"], r["iceberg"]["parts"]), ("0.35", 7))
        self.assertEqual(self.wallet(self.b, "spot", "USDT", "held"), 700)
        self.order(self.s, "sell", ".055", 2000)
        self.assertEqual(self.book("bids"), [["2000", "0.045"]])
        quote = self.f.api(
            "/orders/cancel-all/quote",
            self.b,
            {"wallet": "spot", "symbol": "all", "side": "all", "category": "all"},
        )
        self.f.cmd(
            self.b,
            "cancel_all_orders",
            nonce=quote["id"],
            authorization=quote["authorization"],
        )
        self.assertEqual(self.book("bids"), [])
        self.assertEqual(self.wallet(self.b, "spot", "USDT", "held"), 0)
        self.assertEqual(self.wallet(self.b, "spot"), 3390)
        self.check(1, 1)
        self.f.cli("audit-order-limits")
        self.f.cli("audit-cancel-orders")
