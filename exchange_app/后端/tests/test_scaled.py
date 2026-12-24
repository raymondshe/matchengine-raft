"""One signed authorization, multiple real child orders and independent settlements."""

import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from decimal import Decimal as D
from threading import Barrier
from urllib.parse import urlencode

import test_trade_cooling as cooling
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service

ROOT = "/orders/scaled"
FUT = {
    "market": "futures",
    "symbol": "SOL",
    "lower": "98",
    "upper": "102",
    "quantity": "3",
    "parts": 3,
    "leverage": 5,
}


def spec(**fields):
    return dict(
        {
            "market": "spot",
            "symbol": "ETH",
            "side": "buy",
            "lower": "1800",
            "upper": "2000",
            "quantity": "0.03",
            "parts": 3,
            "distribution": "flat",
            "variance": 0,
            "postOnly": False,
            "leverage": 1,
            "contract": None,
            "effect": "NO_SIDE_EFFECT",
        },
        **fields,
    )


def confirm(q):
    return {"kind": "scaled_order", "terms": q["terms"], "stamp": q["stamp"]}


def nonce():
    return uuid.uuid4().hex


class Scaled(ExpressCase):
    sandbox = True

    def setUp(self):
        super().setUp()
        self.a, self.uid, self.creds = self.user("分批交易")
        self.b, self.other, _ = self.user("对手")
        for t in [self.a, self.b]:
            self.f.cmd(t, "sandbox_fund")
            self.f.cmd(t, "sandbox_trade_assets")
            self.move(t, "spot", 300)
            self.move(t, "futures", 250)
        self.move(self.b, "spot", ".25", "ETH")
        self.wait_for(
            lambda: all(
                (self.f.api("/market?venue=" + v + "&symbol=" + s)["mark"] or {}).get("fresh")
                for s, v in [("SOL", "perp"), ("ETH", "spot")]
            )
        )

    def preview(self, t=None, want=200, **args):
        return self.f.api(ROOT + "/preview", t or self.a, spec(**args), want=want)

    def submit(self, q=None, key=None, t=None, want=200, **args):
        return self.f.api(
            "/command", t or self.a, confirm(q or self.preview(t, **args)), key or nonce(), want=want
        )

    def view(self, key, t=None, want=200, **args):
        return self.f.api(ROOT + "/detail?" + urlencode(dict(args, id=key)), t or self.a, want=want)

    def rows(self, t=None, want=200, **args):
        return self.f.api(ROOT + "?" + urlencode(args), t or self.a, want=want)

    def stop(self, i, t=None, want=200, key=None):
        return self.f.cmd(t or self.a, "scaled_cancel", id=i, nonce=key or nonce(), want=want)

    def audit_all(self, n, legs):
        report = self.f.api("/staff/ledger/audit", self.admin)
        self.assertEqual(
            (report["scaledBatches"], report["scaledOrders"], report["mismatches"]), (n, legs, 0), report
        )
        for name in [
            "audit-wallets",
            "audit-trade-fees",
            "audit-order-limits",
            "audit-support",
            "audit-spot-settlements",
            "audit-perp-closes",
            "audit-isolated-margin",
        ]:
            self.f.cli(name)

    def test_spot_price_improvement_partial_fill_fees_and_batch_cancel(self):
        f, a = self.f, self.a
        f.cmd(
            self.admin,
            "set_trade_fees",
            venue="spot",
            symbol="ETH",
            expected="0",
            makerPpm=500,
            takerPpm=1000,
        )
        f.cmd(a, "set_xlan_mode", expected="0", mode="earn")
        self.order(self.b, "sell", ".012", 1890)
        q = self.preview()
        snap = q["terms"]["snapshot"]
        self.assertEqual(
            (snap["layout"]["required"], snap["layout"]["average"], snap["best"], snap["crosses"]),
            ("57", "1900", "1890", True),
        )
        k = nonce()
        order = self.submit(q, k)
        i = order["id"]
        self.assertEqual(order, self.submit(q, k))
        d = self.view(i)
        self.assertIsNone(d["next"])
        self.assertEqual(
            (d["batch"]["open"], d["batch"]["filled"], d["batch"]["resting"]), (2, "0.012", "0.018")
        )
        self.assertEqual([r["filled"] for r in d["items"]], ["0", "0.01", "0.002"])
        self.assertEqual(
            (d["batch"]["execution"]["held"], d["batch"]["execution"]["average"]), ("34", "1890")
        )
        self.assertEqual(d["items"][1]["commission"]["paid"], "0.00001")
        self.assertEqual(self.wallet(a, "spot", "ETH"), D("0.011988"))
        for row in d["items"]:
            receipt = f.api("/orders/receipt?order=" + row["id"], a)["detail"]
            self.assertEqual(receipt["scaled"], {"id": i, "level": row["level"]})
            self.assertEqual(receipt["orderCapacity"]["symbol"], "ETH")
        self.order(self.b, "sell", ".004", 2000)
        d = self.view(i)
        self.assertEqual(d["batch"]["execution"]["average"], "1917.5")
        self.assertEqual(d["batch"]["execution"]["cash"], "30.68")
        self.assertEqual(d["items"][2]["commission"]["paid"], "0.000004")
        self.assertEqual({o["scaled_id"] for o in self.me(a)["orders"]}, {i})
        self.assertFalse(any("scaled_id" in o for o in self.me(self.b)["orders"]))
        stop = nonce()
        r = self.stop(i, key=stop)
        self.assertEqual((r["count"], r["quantity"]), (2, "0.014"))
        self.assertEqual(r, self.stop(i, key=stop))
        self.stop(i, want=422)
        self.assertEqual(self.view(i)["batch"]["state"], "partial")
        self.assertEqual(self.wallet(a, "spot"), D("269.32"))
        self.assertEqual(self.wallet(a, "spot", field="held"), 0)
        self.audit_all(1, 3)

    def test_perp_open_multiple_lots_and_only_reduce_with_cooling(self):
        f, a, b = self.f, self.a, self.b
        args = {"sym": "SOL", "venue": "perp", "leverage": 5}
        self.order(b, "sell", 1, 100, **args)
        q = self.preview(**FUT)
        self.assertEqual(q["terms"]["snapshot"]["layout"]["required"], "60")
        i = self.submit(q)["id"]
        d = self.view(i)
        self.assertEqual([r["filled"] for r in d["items"]], ["0", "1", "0"])
        self.assertEqual(self.wallet(a, "futures", field="held"), 60)
        lot = f.api("/positions/risk?symbol=SOLUSDT", a)["selected"]["id"]
        proposal = f.api(cooling.ROOT + "/preview", a, {"market": "futures", "days": 1})
        f.api("/command", a, cooling.body(proposal), nonce())
        self.assertEqual(self.view(i)["batch"]["state"], "partial")
        self.preview(**FUT, want=403)
        close = {
            **FUT,
            "leverage": 1,
            "contract": lot,
            "side": "sell",
            "quantity": "1",
            "parts": 2,
            "lower": "102",
            "upper": "104",
        }
        self.preview(**{**close, "side": "buy"}, want=422)
        self.preview(**{**close, "quantity": "1.0001"}, want=422)
        locked = self.order(a, "sell", ".35", 106, contract=lot, intent="close", **args)["id"]

        def quantities():
            p = f.api("/positions/margin?contract=" + lot, a)
            return p["quantity"], p["pendingClose"], p["closeable"]

        self.assertEqual(quantities(), ("1", "0.35", "0.65"))
        self.preview(**close, want=422)
        f.cmd(a, "cancel_order", id=locked)
        self.assertEqual(quantities(), ("1", "0", "1"))
        r = self.submit(**close)
        self.assertEqual(quantities(), ("1", "1", "0"))
        self.preview(**close, want=422)
        self.order(b, "buy", 1, 104, contract=lot, intent="close", **args)
        d = self.view(r["id"])
        self.assertEqual((d["batch"]["state"], d["batch"]["execution"]["average"]), ("filled", "103"))
        self.assertEqual((self.wallet(a, "futures"), self.wallet(a, "futures", field="held")), (253, 0))
        self.assertEqual(d["batch"]["execution"]["held"], "0")
        self.audit_all(2, 5)

    def test_isolated_borrow_budget_improvement_auto_repay_and_cancel(self):
        f, a, b = self.f, self.a, self.b
        f.cmd(self.admin, "sandbox_trade_assets")
        f.cmd(self.admin, "fund_pool", asset="ETH", quantity="0.05")
        self.move(a, "margin:ETH", 120)
        sell = {"market": "margin", "lower": "2000", "upper": "2080", "side": "sell"}
        self.preview(**sell, want=422)
        self.order(b, "buy", ".01", 2010)
        q = self.preview(**sell, effect="AUTO_BORROW_REPAY")
        self.assertEqual(q["terms"]["snapshot"]["borrow"], "0.03")
        i = self.submit(q)["id"]
        d = self.view(i)
        self.assertEqual(
            (d["batch"]["execution"]["borrowed"], d["batch"]["execution"]["cash"]), ("0.03", "20.1")
        )
        self.stop(i)

        def debt():
            return self.me(a)["marginAccounts"]["ETH"]["assets"]["ETH"]["principal"]

        self.assertEqual(debt(), "0.01")
        self.order(b, "sell", ".01", 1990)
        j = self.submit(
            market="margin", lower="1990", upper="2000", quantity="0.01", parts=2, effect="AUTO_REPAY"
        )["id"]
        self.assertEqual(self.view(j)["batch"]["state"], "filled")
        self.assertEqual(debt(), "0")
        self.assertEqual(self.wallet(a, "margin:ETH"), D("120.2"))
        self.audit_all(2, 5)

    # No successful response is needed to recover the original operation.
    def test_two_process_idempotency_abandon_and_safe_single_cancel(self):
        f, a = self.f, self.a
        q = self.preview(distribution="random", variance=10)
        k = nonce()
        with second_service(f) as peer, ThreadPoolExecutor(6) as pool:
            gate = Barrier(6)

            def submit(i):
                gate.wait(10)
                return (peer if i % 2 else f).api("/command", a, confirm(q), k)

            values = list(pool.map(submit, range(6)))
        self.assertTrue(all(r == values[0] for r in values))
        i = values[0]["id"]
        self.assertEqual(f.api(ROOT + "/resolve", a, confirm(q), k)["item"], values[0])
        stale = self.preview()
        n = nonce()
        self.assertEqual(f.api(ROOT + "/resolve", a, confirm(stale), n)["status"], "abandoned")
        self.submit(stale, n, want=409)
        self.submit(q, nonce(), want=(409, 422))
        child = self.view(i)["items"][0]["id"]
        f.cmd(a, "amend_order", id=child, quantity="0.005", price="1810", want=422)
        f.cmd(a, "cancel_order", id=child)
        self.assertEqual(self.view(i)["batch"]["open"], 2)
        self.assertEqual(self.stop(i)["count"], 2)
        self.audit_all(1, 3)

    def test_untrusted_preview_rejected_order_limits_and_last_leg_atomicity(self):
        from test_order_limits import counts, rules

        f, a = self.f, self.a
        for args in [
            {"parts": 1},
            {"parts": 21},
            {"lower": "2000"},
            {"upper": "1800.01"},
            {"upper": "1850.001"},
            {"leverage": 10},
            {"variance": 1},
            {"distribution": "random", "variance": 11},
            {"quantity": ".01001"},
            {"effect": "MARGIN_BUY"},
            {"quantity": ".003"},
        ]:
            self.preview(want=422, **args)
        self.preview(t=self.admin, want=403)
        q = self.preview()
        for other in self.b, self.support:
            self.submit(q, t=other, want=(403, 422))
        fake = deepcopy(q)
        fake["terms"]["snapshot"]["layout"]["rows"][0]["price"] = "1801"
        self.submit(fake, want=422)
        rules(f, self.admin, counts(2))
        self.preview(want=422)
        self.submit(q, want=422)
        rules(f, self.admin, counts(10))
        self.submit(q, want=422)
        q = self.preview()
        f.cmd(
            self.admin, "set_trade_fees", venue="spot", symbol="ETH", expected="0", makerPpm=200, takerPpm=200
        )
        self.submit(q, want=422)
        self.order(self.b, "sell", ".01", 1800)
        q = self.preview()
        before = self.me(a)["wallets"]
        with closing(sqlite3.connect(f.db)) as db, db:
            db.execute(
                "CREATE TRIGGER broken_leg BEFORE INSERT ON scaled_legs WHEN NEW.level=3 BEGIN SELECT RAISE(ABORT,'test last leg failure'); END"
            )
        k = nonce()
        self.submit(q, key=k, want=500)
        self.assertEqual(self.me(a)["wallets"], before)
        self.assertEqual(self.rows()["items"], [])
        with closing(sqlite3.connect(f.db)) as db, db:
            self.assertEqual(db.execute("SELECT COUNT(*) FROM fills").fetchone(), (0,))
            db.execute("DROP TRIGGER broken_leg")
        self.assertEqual(self.view(self.submit(q, key=k)["id"])["batch"]["filled"], "0.01")
        self.audit_all(1, 3)

    def test_distributions_pagination_admin_support_and_post_only(self):
        f, a = self.f, self.a
        ids = []
        for d in ("ascending", "descending", "flat", "random"):
            q = self.preview(
                quantity="0.0301",
                lower="1899.99",
                upper="1900.02",
                distribution=d,
                variance=10 if d == "random" else 0,
                postOnly=True,
            )
            expected = q["terms"]["snapshot"]["layout"]["rows"]
            amounts = [D(r["quantity"]) for r in expected]
            self.assertEqual(sum(amounts), D(".0301"))
            self.assertEqual([r["price"] for r in expected], ["1899.99", "1900.01", "1900.02"])
            if d == "ascending":
                self.assertTrue(amounts[0] < amounts[1] < amounts[2])
            if d == "descending":
                self.assertTrue(amounts[0] > amounts[1] > amounts[2])
            if d == "random":
                self.assertTrue(all(abs(v - D(".01")) <= D(".0011") for v in amounts))
            i = self.submit(q)["id"]
            self.assertEqual([D(r["quantity"]) for r in self.view(i)["items"]], amounts)
            ids.append(i)
            if len(ids) < 4:
                self.stop(i)
        first = self.rows(limit=2)
        rest = self.rows(limit=2, before=first["next"])
        self.assertEqual([r["id"] for r in first["items"] + rest["items"]], list(reversed(ids)))
        self.assertEqual(
            self.rows(self.admin, scope="platform", market="spot", symbol="ETH", uid=self.uid, active="true")[
                "items"
            ][0]["id"],
            i,
        )
        self.rows(self.support, scope="platform", want=403)
        self.rows(self.b, uid=self.uid, want=403)
        self.view(i, self.b, want=422)
        self.stop(i, self.b, want=422)
        ref = {"type": "scaled", "id": i}
        f.api("/tickets/receipt", self.b, ref, want=422)
        path = "/tickets/" + f.cmd(a, "ticket", receipt=ref, body="核对挂单")["id"] + "/messages"
        self.assertIsNone(f.api(path, self.support)["caseReceipt"])
        f.cmd(self.support, "claim_ticket", id=path.split("/")[2])
        self.stop(i)
        card = f.api(path, self.support)["caseReceipt"]
        self.assertEqual((card["initial"]["state"], card["current"]["state"]), ("active", "closed"))
        self.assertFalse(
            set(card["current"]) & {"owner", "contract", "nonce", "stamp", "snapshot", "balance", "borrowed"}
        )
        self.order(self.b, "sell", ".01", 1899)
        self.preview(postOnly=True, want=422)
        self.audit_all(4, 12)

    def test_stream_and_reconnect_keep_order_origin_after_cancellation(self):
        from test_account_stream import SNAPSHOT, PrivateSocket

        f, a = self.f, self.a
        c = f.api(SNAPSHOT, a)["accountStream"]["cursor"]
        with closing(PrivateSocket(f)) as channel:
            self.assertEqual(channel.subscribe(channel.proof(f, a), c)["event"], "ready")
            i = self.submit()["id"]
            r = channel.next("update")
            for orders in [r["orders"], f.api(SNAPSHOT, a)["orders"]]:
                self.assertEqual({o["scaled_id"] for o in orders}, {i})
                self.assertEqual(sorted(o["scaled_level"] for o in orders), [1, 2, 3])
        self.stop(i)
        with closing(PrivateSocket(f)) as channel:
            change = channel.subscribe(channel.proof(f, a), r["cursor"])
            self.assertEqual([v["state"] for v in change["orders"]], ["cancelled"] * 3)
        self.audit_all(1, 3)

    def test_late_borrow_increase_rejected_and_prior_state_survives(self):
        f, a = self.f, self.a
        f.cmd(self.admin, "sandbox_trade_assets")
        f.cmd(self.admin, "fund_pool", asset="ETH", quantity="0.05")
        self.move(a, "margin:ETH", 120)
        self.move(a, "margin:ETH", ".01", "ETH")
        q = self.preview(market="margin", lower="2000", upper="2080", side="sell", effect="MARGIN_BUY")
        self.assertEqual(q["terms"]["snapshot"]["borrow"], "0.02")
        self.move(a, "funding", ".005", "ETH", source="margin:ETH")
        self.submit(q, want=422)
        self.assertEqual(self.wallet(a, "margin:ETH", "ETH"), D(".005"))
        self.audit_all(0, 0)

    # Prevented quantities and cancelled quantities must never appear as fills.
    def test_self_trade_maker_remains_and_cancel_does_not_touch_it(self):
        self.move(self.a, "spot", ".05", "ETH")
        maker = self.order(self.a, "sell", ".02", 1899)["id"]
        i = self.submit()["id"]
        d = self.view(i)
        self.assertEqual([r["state"] for r in d["items"]], ["open", "expired_in_match", "expired_in_match"])
        self.assertEqual([r["prevented"] for r in d["items"]], ["0", "0.01", "0.01"])
        self.assertEqual(d["batch"]["filled"], "0")
        self.assertEqual(self.stop(i)["count"], 1)
        self.assertEqual(self.view(i)["batch"]["state"], "closed")
        self.assertEqual(self.wallet(self.a, "spot", "ETH", "held"), D(".02"))
        self.f.cmd(self.a, "cancel_order", id=maker)
        self.f.cli("audit-self-trades")
        self.audit_all(1, 3)

    def test_twenty_legs_concurrent_cancel_and_trade_settle_only_once(self):
        f, a, b = self.f, self.a, self.b
        i = self.submit(parts=20, quantity="0.1", distribution="random", variance=10)["id"]
        self.assertEqual(self.view(i)["batch"]["open"], 20)
        gate = Barrier(2)
        with second_service(f) as peer, ThreadPoolExecutor(2) as pool:

            def take():
                gate.wait(10)
                return peer.cmd(
                    b,
                    "order",
                    venue="spot",
                    symbol="ETH",
                    side="sell",
                    quantity="0.01",
                    price="1800",
                    type="limit",
                )

            task = pool.submit(take)
            gate.wait(10)
            cancelled = self.stop(i)
            sold = task.result()
        d = self.view(i)
        self.assertEqual(D(sold["filled"]) + D(cancelled["quantity"]), D(".1"))
        self.assertEqual(D(d["batch"]["filled"]), D(sold["filled"]))
        self.assertEqual(d["batch"]["open"], 0)
        self.assertEqual(self.wallet(a, "spot", "ETH"), D(sold["filled"]))
        self.assertEqual(self.wallet(a, "spot", field="held"), 0)
        self.assertEqual(self.wallet(a, "spot") + D(d["batch"]["execution"]["cash"]), 300)
        self.audit_all(1, 20)

    def test_audit_rejects_tampered_copies_even_with_restored_triggers(self):
        from test_ledger_recovery import command

        self.order(self.b, "sell", ".012", 1890)
        i = self.submit()["id"]
        self.stop(i)
        self.audit_all(1, 3)
        for n, (guard, query) in enumerate(
            [
                ("scaled_order_fixed", "UPDATE scaled_orders SET quantity=quantity+1"),
                ("scaled_leg_fixed", "UPDATE scaled_legs SET borrowed=1 WHERE level=2"),
                ("scaled_leg_keep", "DELETE FROM scaled_legs WHERE level=2"),
                ("scaled_cancel_fixed", "UPDATE scaled_cancellations SET quantity=quantity-1"),
            ]
        ):
            path = self.f.path / ("copy" + str(n) + ".sqlite")
            with (
                closing(sqlite3.connect(self.f.db)) as original,
                closing(sqlite3.connect(path)) as copy,
                copy,
            ):
                original.backup(copy)
                with self.assertRaises(sqlite3.IntegrityError):
                    copy.execute(query)
                ddl = copy.execute("SELECT sql FROM sqlite_schema WHERE name=?", (guard,)).fetchone()[0]
                copy.execute("DROP TRIGGER " + guard)
                copy.execute(query)
                copy.execute(ddl)
            self.assertIn("资金总账存在差异", command(self.f, "audit-wallets", db=path, ok=False))

    # BNB election and XLAN availability are resolved at each fill, including partial fills.
    def test_mixed_fee_assets_and_platform_rewards_follow_individual_fills(self):
        f, a, b = self.f, self.a, self.b
        f.cmd(
            self.admin,
            "set_trade_fees",
            venue="spot",
            symbol="ETH",
            expected="0",
            makerPpm=500,
            takerPpm=1000,
        )
        self.move(a, "spot", 1, "BNB")
        xlan = f.cmd(a, "set_xlan_mode", mode="earn", expected="0")
        enabled = f.cmd(a, "set_bnb_fee", enabled=True, expected="0")
        self.wait_for(lambda: (f.api("/market?venue=spot&symbol=BNB")["mark"] or {}).get("fresh"))
        i = self.submit()["id"]
        self.order(b, "sell", ".005", 2000)
        f.cmd(a, "set_bnb_fee", enabled=False, expected=enabled["revision"])
        self.order(b, "sell", ".005", 2000)
        top = self.view(i)["items"][2]
        paid = top["commission"]["paidByAsset"]
        self.assertEqual([v["asset"] for v in paid], ["ETH", "BNB"])
        self.assertEqual(paid[0]["amount"], "0.0000025")
        self.assertEqual(self.wallet(a, "spot", "BNB") + D(paid[1]["amount"]), 1)
        self.assertEqual(self.wallet(a, "spot", "ETH"), D("0.0099975"))
        statement = f.api("/orders/receipt?order=" + top["id"], a)
        self.assertEqual(statement["detail"]["commission"], top["commission"])

        def credits():
            return f.api("/fees/xlan", a)

        self.assertGreater(D(credits()["available"]), 0)
        f.cmd(a, "set_xlan_mode", mode="auto", expected=xlan["revision"])
        self.order(b, "sell", ".005", 1900)
        leg = self.view(i)["items"][1]
        item = f.api("/fees/xlan?reference=" + leg["id"], a)["items"][0]
        self.assertEqual(item["state"], "spent")
        self.assertEqual(D(item["refund"]), self.wallet(a, "funding", "ETH") - D("0.5"))
        self.stop(i)
        self.audit_all(1, 3)
