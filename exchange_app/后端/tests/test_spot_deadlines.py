"""Signed spot and isolated GTD orders, tested against the real matching and credit engines."""

import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D

import test_isolated_credit as credit
import test_order_amendments as edits
import test_order_deadlines as deadlines
from test_c2c_incoming import second_service
from test_platform import PlatformCase


def terms(end=None):
    return dict(timeInForce="GTD", goodTillDate=end or (int(time.time()) + 1100) * 1000)


class SpotDeadlines(PlatformCase):
    setUp = credit.IsolatedCredit.setUp

    def tearDown(self):
        for t in self.traders:
            for r in self.me(t)["orders"]:
                if r["state"] == "open":
                    self.cancel(t, r["id"])
        self.assertEqual(self.rows("PRAGMA foreign_key_check"), [])
        self.assertEqual(
            self.rows(
                "SELECT 1 FROM orders WHERE borrow_reserve<0 OR borrow_reserve>reserve OR (state<>'open' AND borrow_reserve<>0)"
            ),
            [],
        )
        super().tearDown()

    trader = credit.IsolatedCredit.trader
    trade = credit.IsolatedCredit.trade
    cancel = credit.IsolatedCredit.cancel
    earlier = deadlines.OrderDeadlines.earlier
    report = deadlines.OrderDeadlines.report
    edit = edits.Amendments.edit
    current = edits.Amendments.current

    def spot(self):
        return self.trader(2500, 1, "spot")[0]

    def expired(self, t, id):
        self.wait_for(lambda: self.report(t, id)["detail"]["state"] == "expired")
        return self.report(t, id)["detail"]["expiry"]

    def rows(self, q, *args):
        with closing(sqlite3.connect(self.f.db)) as db:
            return db.execute(q, args).fetchall()

    def check(self):
        for k in (
            "audit-order-deadlines",
            "audit-wallets",
            "audit-isolated-margin",
            "audit-order-limits",
        ):
            self.f.cli(k)

    def test_spot_buy_partial_receipt_and_seller_fully_filled(self):
        a = self.spot()
        b = self.spot()
        q = terms()
        nonce = uuid.uuid4().hex
        order = self.order(a, "buy", ".3", 2000, nonce=nonce, **q)
        self.assertEqual(order["timeInForce"], "GTD")
        self.assertEqual(order, self.order(a, "buy", ".3", 2000, nonce=nonce, **q))
        oid = order["id"]
        self.assertEqual(self.current(a, oid)["time_in_force"], "GTD")
        r = self.order(b, "sell", ".1", 1990, **q)
        self.assertEqual(r["state"], "filled")
        self.assertEqual(
            self.rows(
                "select active,expired_ms from order_deadlines where order_id=?",
                r["id"],
            ),
            [(0, None)],
        )
        self.report(b, oid, 422)
        self.report("", oid, 401)
        ticket = self.f.cmd(
            a, "ticket", receipt={"type": "order", "id": oid}, body="请核对定时解冻"
        )["id"]
        self.earlier([oid], (int(time.time()) + 1) * 1000)
        x = self.expired(a, oid)
        self.assertEqual(
            (x["quantity"], x["asset"], x["released"], x["repaid"]),
            ("0.2", "USDT", "400", "0"),
        )
        self.assertEqual(self.wallet(a, "spot"), 2300)
        self.assertEqual(self.wallet(a, "spot", "ETH"), D("1.1"))
        self.assertEqual(
            self.f.api("/tickets/" + ticket + "/messages", a)["caseReceipt"]["current"][
                "expiry"
            ],
            x,
        )
        self.check()

    def test_sell_amend_keep_replace_keep_deadline_under_ten_minutes(self):
        a = self.spot()
        oid = self.order(a, "sell", ".3", 2100, **terms())["id"]
        end = (int(time.time()) + 4) * 1000
        self.earlier([oid], end)
        before = self.current(a, oid)
        self.edit(a, before, ".2", 2100, goodTillDate=end + 1000, want=422)
        keep = self.edit(a, before, ".2", 2100)
        self.assertEqual((keep["method"], keep["goodTillDate"]), ("keep", end))
        new = self.edit(a, self.current(a, oid), ".15", 2090)
        self.assertNotEqual(new["id"], oid)
        self.assertEqual(
            (new["method"], new["timeInForce"], new["goodTillDate"]),
            ("replace", "GTD", end),
        )
        self.assertEqual(self.report(a, oid)["detail"]["state"], "cancelled")
        x = self.expired(a, new["id"])
        self.assertEqual((x["released"], x["asset"], x["repaid"]), ("0.15", "ETH", "0"))
        self.assertEqual(self.wallet(a, "spot", "ETH"), 1)
        self.assertEqual(self.wallet(a, "spot", "ETH", "held"), 0)
        self.check()

    def test_margin_borrowed_base_repaid_only_when_authorized(self):
        orders = []
        for automatic in (True, False):
            a, uid = self.trader(1000)
            oid = self.trade(
                a,
                "sell",
                ".1",
                2050,
                maxBorrow=".1",
                autoRepayAtCancel=automatic,
                **terms(),
            )["id"]
            orders.append((a, uid, oid, automatic))
        self.earlier([v[2] for v in orders], (int(time.time()) + 1) * 1000)
        for t, uid, oid, auto in orders:
            x = self.expired(t, oid)
            self.assertEqual(
                (x["quantity"], x["asset"], x["released"], x["repaid"]),
                ("0.1", "ETH", "0.1", "0.1" if auto else "0"),
            )
            self.assertEqual(
                self.wallet(t, "margin:ETH", "ETH"), 0 if auto else D(".1")
            )
            self.assertEqual(
                self.rows(
                    "select amount from margin_loan_events where uid=? and order_id=? and source='gtd'",
                    uid,
                    oid,
                ),
                [(10000000,)] if auto else [],
            )
        self.check()

    def test_margin_buy_partial_repay_only_released_borrow_reserve(self):
        a, _ = self.trader(300)
        b = self.spot()
        oid = self.trade(a, "buy", ".2", 2000, maxBorrow="100", **terms())["id"]
        self.order(b, "sell", ".17", 2000)
        self.earlier([oid], (int(time.time()) + 1) * 1000)
        x = self.expired(a, oid)
        self.assertEqual(
            (x["asset"], x["quantity"], x["released"], x["repaid"]),
            ("USDT", "0.03", "60", "60"),
        )
        self.assertEqual(self.wallet(a, "margin:ETH", "USDT"), 0)
        self.assertEqual(self.wallet(a, "margin:ETH", "ETH"), D(".17"))
        self.check()

    def test_iceberg_time_expiry_releases_hidden_and_visible_quantity(self):
        a = self.spot()
        b = self.spot()
        oid = self.f.cmd(
            a,
            "iceberg_order",
            venue="spot",
            wallet="spot",
            symbol="ETH",
            side="sell",
            type="limit",
            price="2100",
            quantity=".4",
            icebergQty=".1",
            **terms(),
        )["id"]
        self.order(b, "buy", ".15", 2100)
        self.earlier([oid], (int(time.time()) + 1) * 1000)
        x = self.expired(a, oid)
        self.assertEqual((x["released"], x["asset"]), ("0.25", "ETH"))
        self.assertEqual(self.wallet(a, "spot", "ETH"), D(".85"))
        self.assertEqual(self.wallet(a, "spot", "USDT"), 2815)
        self.check()
        from test_ledger_recovery import command

        self.assertGreaterEqual(command(self.f, "audit-wallets")["icebergRefills"], 1)

    def test_timely_cancel_and_single_settlement_across_two_processes(self):
        t = self.spot()
        old = self.order(t, "buy", ".1", 1900, **terms())["id"]
        self.cancel(t, old)
        self.assertEqual(
            self.rows(
                "select active,expired_ms from order_deadlines where order_id=?", old
            ),
            [(0, None)],
        )
        with second_service(self.f) as peer:
            nonce = uuid.uuid4().hex
            q = dict(
                kind="order",
                venue="spot",
                symbol="ETH",
                type="limit",
                side="sell",
                price="2050",
                quantity=".1",
                **terms(),
            )
            with ThreadPoolExecutor(6) as pool:
                ids = list(
                    pool.map(
                        lambda i: (peer if i % 2 else self.f).api(
                            "/command", t, q, nonce
                        )["id"],
                        range(10),
                    )
                )
            self.assertEqual(len(set(ids)), 1)
            self.earlier([ids[0]], (int(time.time()) + 1) * 1000)
            self.expired(t, ids[0])
            self.assertEqual(
                self.rows(
                    "select free_delta,held_delta from movements where ref=? and reason='现货限价委托按时到期'",
                    ids[0],
                ),
                [(10000000, -10000000)],
            )
        self.check()

    def test_overdue_better_quote_is_not_matched_or_used_for_peg(self):
        a = self.spot()
        b = self.spot()
        first = self.order(a, "sell", ".1", 2010, **terms())["id"]
        second = self.order(a, "sell", ".2", 2020, **terms())["id"]
        self.earlier([first], int(time.time()) * 1000)
        taken = self.order(b, "buy", ".1", 2020, timeInForce="FOK")
        self.assertEqual(
            (taken["filled"], self.report(a, second)["items"][0]["price"]),
            ("0.1", "2020"),
        )
        self.assertEqual(self.expired(a, first)["released"], "0.1")
        self.assertFalse(self.report(a, first)["items"])
        peg = self.f.cmd(
            b,
            "spot_peg_order",
            venue="spot",
            wallet="spot",
            symbol="ETH",
            side="buy",
            type="limit",
            quantity=".1",
            pegPriceType="MARKET_PEG",
            pegOffsetType="PRICE_LEVEL",
            pegOffsetValue=0,
            **terms(),
        )
        self.assertEqual(peg["timeInForce"], "GTD")
        self.assertEqual(peg["spotPeg"]["peggedPrice"], "2020")
        self.check()
        self.f.cli("audit-spot-pegs")

    def test_terms_rollback_and_reject_mixed_types(self):
        t = self.spot()
        baseline = self.me(t)["wallets"]
        q = terms()
        for args in [
            dict(kind="market", **q),
            dict(kind="limit_maker", **q),
            dict(timeInForce="GTC", goodTillDate=q["goodTillDate"]),
            dict(timeInForce="GTD"),
            terms(int(time.time()) * 1000),
            dict(timeInForce="GTD", goodTillDate=True),
        ]:
            self.order(t, "buy", ".1", 1900, want=422, **args)
        self.assertEqual(baseline, self.me(t)["wallets"])
        self.assertFalse(self.me(t)["orders"])
        self.check()

    def test_stp_then_gtd_only_attributes_its_own_repayment(self):
        a, _ = self.trader(1000)
        self.move(a, "spot", 100, source="margin:ETH")
        oid = self.trade(a, "sell", ".1", 2050, maxBorrow=".1", **terms())["id"]
        stp = self.order(a, "buy", ".03", 2050, selfTradePreventionMode="DECREMENT")
        self.assertEqual(stp["preventedQuantity"], "0.03")
        self.earlier([oid], (int(time.time()) + 1) * 1000)
        x = self.expired(a, oid)
        self.assertEqual(
            (x["quantity"], x["asset"], x["released"], x["repaid"]),
            ("0.07", "ETH", "0.07", "0.07"),
        )
        self.assertEqual(
            self.rows(
                "select source,amount from margin_loan_events where order_id=? and action='repay' order by seq",
                oid,
            ),
            [("expiry", 3000000), ("gtd", 7000000)],
        )
        self.f.cli("audit-self-trades")
        self.check()

    def test_offline_audit_rejects_mislinked_payment_and_missing_proof(self):
        from test_ledger_recovery import command

        a, _ = self.trader(1000)
        oid = self.trade(a, "sell", ".1", 2050, maxBorrow=".1", **terms())["id"]
        self.earlier([oid], (int(time.time()) + 1) * 1000)
        self.expired(a, oid)
        self.check()
        copy = self.f.path / "damaged-deadline.sqlite3"
        for edit in [
            "update spot_deadline_releases set repayment=null where order_id=?",
            "update spot_deadline_releases set borrowed=1 where order_id=?",
            "update spot_deadline_releases set movement=-1 where order_id=?",
            "delete from spot_deadline_releases where order_id=?",
            "update order_deadlines set released=released+1 where order_id=?",
            "update margin_loan_events set source='expiry' where order_id=? and source='gtd'",
        ]:
            with (
                closing(sqlite3.connect(self.f.db)) as source,
                closing(sqlite3.connect(copy)) as dest,
                dest,
            ):
                source.backup(dest)
                self.assertEqual(dest.execute(edit, (oid,)).rowcount, 1)
            command(self.f, "audit-order-deadlines", db=copy, ok=False)
