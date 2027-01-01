"""Private wallet reconciliation against real reserve sources and independent prices."""

import sqlite3
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
from urllib.parse import urlencode

import test_withdrawals as withdraw
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_convert import PAIR
from test_earn import deposit, terms
from test_ledger_recovery import command
from test_spot_conditions import leg
from test_spot_order_lists import pending

ROOT = "/wallets/portfolio"
HOLDS = "/wallets/reserves"


def cell(r, wallet, asset="USDT"):
    return next(x for x in r["items"] if (x["wallet"], x["asset"]) == (wallet, asset))


class Portfolio(ExpressCase):
    sandbox = True

    def setUp(self):
        super().setUp()
        self.a, self.uid, self.creds = self.user("资产分析")
        self.b, self.other, _ = self.user("资产对手")
        for t in self.a, self.b:
            self.f.cmd(t, "sandbox_fund")
            self.f.cmd(t, "sandbox_trade_assets")
            self.move(t, "spot", 300)
            self.move(t, "futures", 250)
        self.move(self.b, "spot", ".4", "ETH")
        self.wait_for(lambda: len(self.book()["quotes"]) == 4 and self.book()["total"]["net"] == "4400")

    def book(self, t=None, want=200, **query):
        return self.f.api(ROOT + "?" + urlencode(query), t or self.a, want=want)

    def locks(self, wallet="spot", asset="USDT", t=None, want=200, **query):
        return self.f.api(
            HOLDS + "?" + urlencode({"wallet": wallet, "asset": asset, **query}), t or self.a, want=want
        )

    def verify_all(self, n):
        r = self.book()
        self.assertTrue(r["reconciled"])
        self.assertEqual(sum(b["locks"] for b in r["items"]), n)
        for b in r["items"]:
            self.assertEqual(b["held"], b["explained"])
            if b["locks"]:
                d = self.locks(b["wallet"], b["asset"], limit=80)
                self.assertEqual(d["held"], b["held"])
                self.assertEqual(sum(D(o["amount"]) for o in d["items"]), D(b["held"]))
        audit = self.f.api("/staff/ledger/audit", self.admin)
        self.assertEqual((audit["reserveDifferences"], audit["mismatches"]), (0, 0), audit)
        self.f.cli("audit-wallets")
        self.f.cli("audit-support")

    def populate(self):
        f, a, b = self.f, self.a, self.b
        f.cmd(self.admin, "sandbox_trade_assets")
        f.cmd(self.admin, "fund_pool", asset="ETH", quantity=".15")
        self.move(a, "margin:ETH", 100)
        f.cmd(a, "borrow", symbol="ETH", asset="ETH", quantity=".03")
        self.order(a, "sell", ".02", 2100, wallet="margin:ETH")
        fields = {"venue": "perp", "sym": "SOL", "leverage": 5}
        self.order(b, "sell", "2", 99, **fields)
        self.order(a, "buy", "2", 99, **fields)
        self.order(a, "buy", "1", 98, **fields)
        return self.order(a, "buy", ".04", 1900)["id"]

    def test_equity_is_net_of_debt_and_contains_open_lots_only_once(self):
        self.populate()
        r = self.book()
        self.assertEqual(r["total"], {"gross": "4460", "debt": "60", "unrealized": "2", "net": "4402"})
        self.assertEqual(r["positions"], [{"symbol": "SOL", "open": 1, "unrealized": "2"}])
        self.assertEqual(cell(r, "margin:ETH", "ETH")["net"], "0")
        self.assertEqual(cell(r, "futures")["net"], "252")
        self.assertEqual(
            {i["source"]: i["amount"] for i in self.locks("futures")["items"]},
            {"position": "39.6", "order": "19.6"},
        )
        self.assertEqual(self.locks("margin:ETH", "ETH")["held"], "0.02")
        self.assertEqual(self.book(self.b)["total"]["net"], "4398")
        light = self.book(details="false")
        self.assertEqual(light["total"], r["total"])
        self.assertIsNone(light["reconciled"])
        self.assertTrue(all(x["locks"] is None for x in light["items"]))
        self.verify_all(4)

    def test_roles_session_pagination_and_stale_cursor(self):
        f, a = self.f, self.a
        f.api(ROOT, want=401)
        for t, kw in [
            (a, {"scope": "platform", "uid": self.other}),
            (self.support, {"scope": "platform", "uid": self.uid}),
            (self.admin, {}),
            (self.b, {"uid": self.uid}),
        ]:
            self.book(t, want=403, **kw)
            self.locks(t=t, want=403, **kw)
        self.locks(wallet="no-such", want=422)
        keys = [self.order(a, "buy", ".01", 1800 + k)["id"] for k in range(8)]
        first = self.locks(limit=3)
        nxt = first["next"]
        second = self.locks(limit=3, before=nxt)
        last = self.locks(limit=3, before=second["next"])
        self.assertIsNone(last["next"])
        self.assertEqual([x["reference"] for p in (first, second, last) for x in p["items"]], keys[::-1])
        self.locks(limit=2, before=nxt, want=422)
        self.locks(limit=3, before=nxt + "b", want=422)
        self.locks(limit=3, before=nxt, wallet="futures", want=422)
        self.locks(t=self.admin, scope="platform", uid=self.uid, limit=3, before=nxt, want=422)
        admin = self.book(self.admin, scope="platform", uid=self.uid)
        self.assertEqual(admin["owner"], self.uid)
        self.assertNotEqual(admin["actor"], self.uid)
        self.assertEqual(self.locks(t=self.admin, scope="platform", uid=self.uid)["count"], 8)
        f.cmd(a, "cancel_order", id=keys[1])
        self.locks(limit=3, before=nxt, want=422)
        self.verify_all(7)

    # OCO extra collateral and the resting order are distinct pieces of one reservation.
    def test_oco_and_locked_proceeds_never_double_count(self):
        f, a, b = self.f, self.a, self.b
        self.order(b, "sell", ".01", 2000)
        self.order(a, "buy", ".01", 2000)
        plan = f.cmd(
            a,
            "spot_condition",
            symbol="ETH",
            wallet="spot",
            side="buy",
            quantity=".1",
            takeProfit=leg("maker", 1950),
            stopLoss=leg("market", 2100, 2050),
        )
        self.assertEqual(
            {r["source"]: r["amount"] for r in self.locks()["items"]}, {"order": "195", "condition": "15"}
        )
        self.verify_all(2)
        self.order(b, "sell", ".04", 1950)
        self.assertEqual(self.locks()["held"], "117")
        self.verify_all(1)
        f.cmd(a, "cancel_order", id=plan["makerId"])
        working = f.cmd(
            a,
            "spot_order_list",
            venue="spot",
            wallet="spot",
            symbol="ETH",
            side="buy",
            type="limit",
            price="2000",
            quantity=".1",
            followUp=pending("proceeds"),
        )
        self.order(b, "sell", ".035", 2000)
        x = self.locks(asset="ETH")["items"][0]
        self.assertEqual((x["source"], x["reference"], x["amount"]), ("proceeds", working["id"], "0.035"))
        self.assertEqual(self.locks()["held"], "130")
        self.verify_all(2)
        f.cmd(a, "cancel_order", id=working["id"])
        self.verify_all(0)

    def test_limited_support_card_tracks_remaining_amount_and_survives_cancellation(self):
        f, a, b = self.f, self.a, self.b
        key = self.order(a, "buy", ".1", 1900)["id"]
        i = self.locks()["items"][0]
        self.assertEqual(i["id"], "order:" + key)
        ref = {"type": "reserve", "id": i["id"]}
        records = "/tickets/records?type=reserve"
        self.assertEqual(f.api(records, a)["items"][0]["key"], ref)
        self.assertEqual(f.api(records + "&reference=" + i["id"], b)["items"], [])
        f.api("/tickets/receipt", b, ref, want=422)
        f.cmd(b, "ticket", receipt=ref, body="forged", want=422)
        ticket = f.cmd(a, "ticket", receipt=ref, body="为什么这笔资金还在冻结？")["id"]
        path = "/tickets/" + ticket + "/messages"
        self.assertIsNone(f.api(path, self.support)["caseReceipt"])
        f.cmd(self.support, "claim_ticket", id=ticket)
        self.order(b, "sell", ".04", 1900)

        def receipt():
            return f.api(path, self.support)["caseReceipt"]

        proof = receipt()
        self.assertEqual(proof["initial"]["amount"], "190")
        self.assertEqual(proof["current"]["amount"], "114")
        self.assertEqual(
            set(proof["current"]),
            {"asset", "wallet", "source", "symbol", "side", "amount", "state", "created"},
        )
        f.cmd(a, "cancel_order", id=key)
        self.assertEqual(receipt()["current"]["state"], "released")
        self.assertEqual(receipt()["current"]["amount"], "0")
        self.assertEqual(f.api(records, a)["items"], [])
        f.stop()
        f.start()
        self.assertEqual(receipt()["initial"], proof["initial"])
        self.verify_all(0)
        path_copy = f.path / "support-tamper.sqlite3"
        with closing(sqlite3.connect(f.db)) as src, closing(sqlite3.connect(path_copy)) as altered, altered:
            src.backup(altered)
            altered.execute(
                "UPDATE support_cases SET snapshot=json_set(snapshot,'$.amount','189.999') WHERE ticket=?",
                (ticket,),
            )
        self.assertIn("凭证快照待核对", command(f, "audit-support", db=path_copy, ok=False))

    def test_merchant_collateral_inventory_and_open_order_escrow(self):
        m, _ = self.merchant("冻结核对商户")
        self.ad(m, "7.12")
        before = self.book(m)
        self.assertEqual(before["total"]["net"], "1000")
        self.assertEqual(self.locks("merchant_bond", t=m)["items"][0]["amount"], "100")
        self.assertEqual(self.locks("funding", t=m)["items"][0]["amount"], "50")
        offer = self.preview(self.a)
        order = self.place(self.a, offer)
        rows = self.locks("funding", t=m)
        self.assertEqual({x["source"]: x["amount"] for x in rows["items"]}, {"escrow": "10", "ad": "40"})
        self.assertNotIn("private-payout", str(rows))
        self.assertEqual(self.book(m)["total"], before["total"])
        self.assertTrue(self.book(m)["reconciled"])
        self.assertIn(order["id"], [x["reference"] for x in rows["items"]])
        self.verify_all(0)

    def test_reentry_as_merchant_never_reopens_an_earlier_bond_receipt(self):
        f = self.f
        m, uid = self.merchant("商户再次申请")
        key = self.locks("merchant_bond", t=m)["items"][0]["id"]
        ref = {"type": "reserve", "id": key}
        ticket = f.cmd(m, "ticket", body="请核对原保证金", receipt=ref)["id"]
        status = f.cmd(m, "merchant_exit", previousExit="", expectedBond="100", defer=True)
        self.assertEqual(status["status"], "done")
        f.cmd(m, "merchant_apply")
        f.cmd(
            self.admin, "merchant_review", target=uid, decision="approved", required="100", reason="再次核定"
        )
        f.cmd(m, "merchant_pledge", quantity="100")
        current = self.locks("merchant_bond", t=m)
        self.assertEqual((current["count"], current["held"], current["explained"]), (1, "100", "100"))
        self.assertNotEqual(current["items"][0]["id"], key)
        card = f.api("/tickets/" + ticket + "/messages", m)["caseReceipt"]
        self.assertEqual((card["initial"]["amount"], card["current"]["state"]), ("100", "released"))
        self.verify_all(0)

    def test_platform_token_never_reuses_a_reference_price(self):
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
        f.cmd(a, "set_xlan_mode", mode="earn", expected="0")
        self.order(self.b, "sell", ".1", 2000)
        self.order(a, "buy", ".1", 2000)
        r = self.book()
        x = cell(r, "funding", "XLAN")
        self.assertEqual((x["free"], x["excluded"], x["net"]), ("0.01", True, None))
        self.assertEqual(r["total"]["net"], "4399.8")
        self.assertNotIn("XLAN", [v["symbol"] for v in r["quotes"]])
        self.verify_all(0)

    def test_perpetual_mark_independent_of_spot_and_quantity_locked_to_exit(self):
        self.populate()
        f, a = self.f, self.a
        cid = next(x["id"] for x in self.me(a)["contracts"] if x["state"] == "open")
        self.order(a, "sell", ".5", 104, venue="perp", sym="SOL", contract=cid, intent="close", leverage=5)
        f.perp_prices["SOL"] = 101
        self.wait_for(lambda: self.book()["total"]["unrealized"] == "4")
        r = self.book()
        self.assertEqual(r["total"]["net"], "4404")
        self.assertEqual(cell(r, "funding", "SOL")["gross"], "1000")
        self.assertEqual(self.locks("futures")["count"], 2)
        self.verify_all(4)

    def test_readers_never_mix_two_revisions(self):
        f, a = self.f, self.a
        with second_service(f) as peer, ThreadPoolExecutor(3) as pool:

            def worker():
                for _ in range(16):
                    i = peer.cmd(
                        a,
                        "order",
                        venue="spot",
                        symbol="ETH",
                        type="limit",
                        side="buy",
                        quantity=".01",
                        price="1800",
                    )
                    peer.cmd(a, "cancel_order", id=i["id"])

            future = pool.submit(worker)
            for _ in range(24):
                r = self.book()
                self.assertTrue(r["reconciled"])
                self.assertEqual(r["total"]["net"], "4400")
                self.assertIn(cell(r, "spot")["held"], ["0", "18"])
            future.result()
        self.verify_all(0)

    def test_audit_detects_business_change_even_when_journal_totals_match(self):
        key = self.order(self.a, "buy", ".01", 1900)["id"]
        self.verify_all(1)
        path = self.f.path / "copy.sqlite3"
        with closing(sqlite3.connect(self.f.db)) as src, closing(sqlite3.connect(path)) as db, db:
            src.backup(db)
            db.execute("UPDATE orders SET reserve=reserve-1 WHERE id=?", (key,))
        self.assertIn("资金总账存在差异", command(self.f, "audit-wallets", db=path, ok=False))


# Check actual wallet integration with conversion, rewards and email-confirmed payouts.
class OtherWallets(ExpressCase):
    def test_limit_conversion_and_earn_no_deducted_or_double_counted_principal(self):
        f = self.f
        a, _, _ = self.user("资金核对")
        self.credit(a, 500)
        self.credit(self.admin, 10)
        product = f.cmd(self.admin, "earn_publish", **terms())["product"]
        f.cmd(a, "earn_subscribe", **deposit(product))
        lock = f.cmd(a, "convert_plan", pair=PAIR, quantity="20", mode="limit", minimum=".2", days=1)
        report = f.api(ROOT, a)
        self.assertEqual(report["total"]["net"], "500")
        self.assertEqual(cell(report, "earn")["free"], "100")
        self.assertEqual(cell(report, "funding")["free"], "380")
        self.assertTrue(report["reconciled"])
        single = f.api(HOLDS + "?wallet=funding&asset=USDT", a)["items"][0]
        self.assertEqual(
            (single["source"], single["reference"], single["amount"]), ("convert", lock["id"], "20")
        )
        other, _, _ = self.user("闪兑隔离")
        url = "/convert/plans?plan=" + lock["id"]
        self.assertEqual([o["id"] for o in f.api(url, a)["items"]], [lock["id"]])
        self.assertEqual(f.api(url, other)["items"], [])
        self.assertEqual([o["id"] for o in f.api(url + "&scope=platform", self.admin)["items"]], [lock["id"]])
        f.cmd(a, "convert_cancel", plan=lock["id"], revision=lock["revision"])
        self.assertEqual(cell(f.api(ROOT, a), "funding")["held"], "0")
        f.cli("audit-wallets")

    def test_missing_quotes_never_substitute_zero_or_block_unrelated_wallets(self):
        f = self.f
        a, _, _ = self.user("现货缺价")
        self.credit(a, 50)
        b, _, _ = self.user("仅有报价币")
        self.credit(b, 10)
        self.credit(a, "1", native=True)
        f.stop()
        f.env["INDEX_ORIGIN"] = "http://127.0.0.1:1"
        with closing(sqlite3.connect(f.db)) as db, db:
            db.execute("DELETE FROM spot_reference_samples WHERE symbol='ETH'")
        f.start()
        detail = f.api(ROOT, a)
        self.assertEqual(cell(detail, "funding")["gross"], "50")
        self.assertIsNone(cell(detail, "funding", "ETH")["gross"])
        self.assertIsNone(detail["total"]["net"])
        self.assertFalse(detail["quotes"][0]["fresh"])
        self.assertEqual(f.api(ROOT, b)["total"]["net"], "10")
        f.cli("audit-wallets")


class Payout(withdraw.PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.case = withdraw.Withdrawals()
        self.addCleanup(self.case.doCleanups)
        self.case.setUp()
        self.f = self.case.f

    def test_withdrawal_confirmation_then_cancel_preserves_ownership(self):
        w = self.case
        f, a = w.f, w.user1
        q = w.challenge()
        self.assertEqual(len(f.api(ROOT, a)["items"]), 1)
        w.action(q["item"], "confirm", w.proof(q), a)
        r = f.api(ROOT, a)
        self.assertTrue(r["reconciled"])
        self.assertEqual((cell(r, "withdrawal")["held"], r["total"]["net"]), ("12.845678", "80"))
        x = f.api(HOLDS + "?wallet=withdrawal&asset=USDT", a)["items"][0]
        self.assertEqual(x["source"], "withdrawal")
        self.assertNotIn(withdraw.DEST, str(x))
        f.cli("audit-wallets")
        w.action(q["item"], "decision", {"action": "cancel"}, a)
        self.assertEqual(f.api(ROOT, a)["total"]["net"], "80")
        self.assertEqual(f.api(HOLDS + "?wallet=withdrawal&asset=USDT", a)["count"], 0)
        f.cli("audit-wallets")
