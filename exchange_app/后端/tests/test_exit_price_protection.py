"""Guarded OCO and entry exits use the exact mark/print pair across session changes and restarts."""

from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal
import uuid

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_email_security import new_device
from test_ledger_recovery import command as offline


class ProtectedExits(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.uid, self.creds = self.user("价差多仓")
        self.b, _, _ = self.user("价差空仓")
        self.c, _, _ = self.user("流动性")
        self.d, _, _ = self.user("合约成交")
        for trader in (self.a, self.b, self.c, self.d):
            self.credit(trader, 300)
            self.move(trader, "futures", 300)

    def tearDown(self):
        for audit in (
            "audit-exit-coverage",
            "audit-entry-exits",
            "audit-perp-conditions",
        ):
            report = offline(self.f, audit)
            self.assertEqual(report["mismatches"], 0, report)
        super().tearDown()

    def order_at(self, t, side, quantity, price, **kw):
        return self.order(
            t, side, quantity, price, venue="perp", sym="SOL", leverage=3, **kw
        )

    def lot(self):
        self.order_at(self.a, "buy", 1, 100)
        self.order_at(self.b, "sell", 1, 100)
        return self.f.api("/positions/risk?symbol=SOLUSDT", self.a)["selected"]["id"]

    def mark(self, price):
        self.f.prices["SOL"] = price
        self.wait_for(
            lambda: self.f.api("/market?symbol=SOL&venue=perp")["mark"]["price"]
            == str(price),
            38,
        )

    def fixed(self, cid, **extra):
        return (
            dict(
                kind="position_exit",
                contract=cid,
                symbol="SOL",
                strategy="protectedFixed",
                priceProtect=True,
                ruleRevision="0",
                workingType="mark",
                sizeMode="all",
                takeProfit=dict(trigger="104", execution="limit", price="108"),
                stopLoss=dict(trigger="97", execution="market"),
            )
            | extra
        )

    def send(self, body, nonce=None, want=200):
        return self.f.api("/command", self.a, body, nonce or uuid.uuid4().hex, want)

    def current(self, oid, t=None, entry=False, device=None):
        r = self.f.api(
            ("/positions/entry-exits" if entry else "/positions/exits") + "?id=" + oid,
            t or self.a,
            device=device,
        )
        return r["items"][0]

    def test_mark_trigger_stays_armed_and_opposite_print_releases_one_partial_gtc(self):
        cid = self.lot()
        body = self.fixed(cid, followPosition=True)
        nonce = uuid.uuid4().hex
        with second_service(self.f) as peer, ThreadPoolExecutor(8) as pool:
            receipts = list(
                pool.map(
                    lambda n: (peer if n % 2 else self.f).api(
                        "/command", self.a, body, nonce
                    ),
                    range(8),
                )
            )
        self.assertEqual(len({r["id"] for r in receipts}), 1)
        oid = receipts[0]["id"]
        self.assertEqual(receipts[0]["exitProtection"], {"bps": 500, "revision": "0"})
        self.mark(106)
        r = self.current(oid)
        self.assertEqual((r["state"], r["order"], r["leg"]), ("armed", None, None))
        (first,) = r["exitProtection"]["samples"]
        self.assertEqual(
            (
                first["source"],
                first["markPrice"],
                first["tradePrice"],
                first["qualified"],
            ),
            ("mark", "106", "100", False),
        )
        self.assertEqual(
            self.f.api("/positions/risk?symbol=SOLUSDT", self.a)["selected"][
                "closeable"
            ],
            "1",
        )
        self.f.stop()
        self.f.start()
        self.mark(102)
        self.order_at(self.c, "sell", ".1", 103)
        self.order_at(self.d, "buy", ".1", 103)
        self.assertIsNone(
            self.current(oid)["order"]
        )  # Spread recovered with the mark below the trigger.
        self.mark(109)
        self.assertEqual(self.current(oid)["exitProtection"]["samples"], [first])
        self.order_at(self.c, "buy", ".2", 108)
        self.order_at(self.d, "sell", ".3", 108)
        r = self.current(oid)
        self.assertEqual(
            (r["leg"], r["observedPrice"], r["observedSeq"], r["order"]["remaining"]),
            ("takeProfit", "109", None, "1"),
        )
        observed, passed = r["exitProtection"]["samples"]
        self.assertEqual(observed, first)
        self.assertEqual(
            (
                passed["source"],
                passed["markPrice"],
                passed["tradePrice"],
                passed["qualified"],
            ),
            ("contract", "109", "108", True),
        )
        # A separate customer takes part of the resting reduce-only order after first filling the older competing offer.
        self.order_at(self.c, "buy", ".4", 108)
        r = self.current(oid)
        self.assertEqual(
            (r["order"]["filled"], r["order"]["remaining"]), ("0.3", "0.7")
        )
        self.f.cmd(self.a, "cancel_order", id=r["order"]["id"])
        self.assertEqual(
            self.f.api("/positions/risk?symbol=SOLUSDT&selected=" + cid, self.a)[
                "selected"
            ]["closeable"],
            "0.7",
        )
        self.assertEqual(self.send(body, nonce), receipts[0])
        self.assertEqual(self.f.api("/positions/exits?id=" + oid, self.c)["items"], [])
        self.f.api("/positions/exits?scope=platform&id=" + oid, self.support, want=403)
        self.assertEqual(
            self.f.api("/positions/exits?scope=platform&id=" + oid, self.admin)[
                "items"
            ],
            [self.current(oid)],
        )

    def test_entry_boundary_on_companion_mark_releases_partial_close_and_charts(self):
        terms = dict(
            workingType="contract",
            takeProfit="102",
            stopLoss="95",
            priceProtect=True,
            ruleRevision="0",
        )
        entry = self.f.cmd(
            self.a,
            "perp_entry_order",
            venue="perp",
            symbol="SOL",
            side="buy",
            type="limit",
            price="100",
            quantity="1",
            leverage=3,
            entryExit=terms,
        )
        oid = entry["id"]
        self.assertEqual(
            (entry["entryExit"]["state"], entry["entryExit"]["exitProtection"]["bps"]),
            ("waiting", 500),
        )
        self.order_at(self.b, "sell", 1, 100)
        self.mark(99)
        self.order_at(self.c, "sell", ".1", 106)
        self.order_at(self.d, "buy", ".1", 106)
        held = self.current(oid, entry=True)
        self.assertEqual((held["state"], held["attempts"]), ("armed", []))
        self.assertFalse(held["exitProtection"]["samples"][0]["qualified"])
        self.order_at(self.c, "buy", ".4", 101)
        self.mark(100.7)  # Exactly (106 - 100.70) / 106 = 5%.
        r = self.current(oid, entry=True)
        (a,) = r["attempts"]
        last = r["exitProtection"]["samples"][-1]
        self.assertEqual(
            (a["state"], a["filled"], a["price"], a["fillSeq"]),
            ("partial", "0.4", "106", last["fillSeq"]),
        )
        self.assertEqual(
            (last["source"], last["markPrice"], last["tradePrice"], last["qualified"]),
            ("mark", "100.7", "106", True),
        )
        for sample in r["exitProtection"]["samples"]:
            for source, time, price in (
                ("venue-mark", sample["markMs"], sample["markPrice"]),
                ("venue-perp", sample["tradeMs"], sample["tradePrice"]),
            ):
                start = time // 60000 * 60000
                bars = self.f.api(
                    f"/klines?source={source}&symbol=SOLUSDT&interval=1m&startTime={start}&endTime={start + 59999}&limit=1"
                )
                self.assertEqual(bars[0][0], start)
                self.assertLessEqual(Decimal(str(bars[0][3])), Decimal(price))
                self.assertLessEqual(Decimal(price), Decimal(str(bars[0][2])))

    def test_change_device_replace_requires_original_terms_and_freeze_cancels(self):
        cid = self.lot()
        body = self.fixed(cid)
        old = self.send(body)["id"]
        rule = self.f.cmd(
            self.admin, "perp_trigger_rule", symbol="SOL", bps=250, expected="0"
        )["triggerRule"]
        updated = self.fixed(
            cid,
            replace=old,
            expectedLatest=old,
            previousProtectionRevision="0",
            takeProfit=dict(trigger="108", execution="limit", price="108"),
        )
        self.send(updated, want=422)
        updated["ruleRevision"] = rule["revision"]
        without = dict(updated)
        del without["previousProtectionRevision"]
        self.send(without, want=422)
        self.mark(106)
        self.assertEqual(self.current(old)["exitProtection"]["bps"], 500)
        device = new_device()
        proof = self.f.email_proof("device", self.creds, device)
        t = self.f.api("/login", data={**self.creds, **proof}, device=device)["token"]
        self.send(updated, want=401)
        nonce = uuid.uuid4().hex
        ack = self.f.api("/command", t, updated, nonce, device=device)
        self.assertEqual(self.f.api("/command", t, updated, nonce, device=device), ack)
        self.assertEqual(
            ack["exitProtection"], {"revision": rule["revision"], "bps": 250}
        )
        self.assertEqual(self.current(old, t, device=device)["state"], "replaced")
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="验证冻结中的条件委托",
        )
        self.mark(104)
        r = self.f.api("/positions/exits?scope=platform&id=" + ack["id"], self.admin)[
            "items"
        ][0]
        self.assertEqual((r["state"], r["order"]), ("cancelled", None))

    def test_short_stop_inherited_cap_and_earliest_qualifying_fill(self):
        cid = self.lot()
        body = self.fixed(
            cid,
            workingType="contract",
            followPosition=True,
            sizeMode="fixed",
            quantity="0.8",
            takeProfit=dict(trigger="96", execution="market"),
            stopLoss=dict(trigger="105", execution="limit", price="95"),
        )
        root = self.f.api("/command", self.b, body, uuid.uuid4().hex)["id"]
        self.order_at(self.c, "buy", ".6", 100)
        self.order_at(self.a, "sell", ".6", 100, intent="close", contract=cid)

        def family():
            return self.f.api("/positions/exits?family=" + root, self.b)["items"]

        before = family()
        self.assertEqual(
            sorted(row["coverage"]["cap"] for row in before), ["0.4", "0.4"]
        )
        self.assertTrue(all(row["exitProtection"]["bps"] == 500 for row in before))
        self.mark(100)
        self.order_at(self.c, "sell", ".1", 105)
        self.order_at(self.c, "sell", ".1", 106)
        self.order_at(self.d, "buy", ".2", 106)
        for row in family():
            self.assertEqual(
                (row["leg"], row["observedPrice"], row["order"]["quantity"]),
                ("stopLoss", "105", "0.4"),
            )
            (sample,) = row["exitProtection"]["samples"]
            self.assertEqual(
                (sample["source"], sample["fillSeq"], sample["tradePrice"]),
                ("contract", row["observedSeq"], "105"),
            )
        self.assertEqual(len({row["observedSeq"] for row in family()}), 1)
