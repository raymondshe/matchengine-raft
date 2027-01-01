"""Cost lot provenance over disposable signed wallet flows. No public network or persistent data."""

import sqlite3
import time
from contextlib import closing
from decimal import Decimal as D
from unittest import TestCase

import test_bnb_fees as bnb
import test_convert as swap
import test_earn as earn
import test_margin_exit as margin_exit
import test_spot_deliveries as spot
import test_withdrawals as payout
from test_reinvest import enable, shift_offer
from test_spot_basis import report
from test_transfer_batches import BASE, intent, key, leg


def batch(t, rows):
    q = t.f.api(BASE + "/preview", t.b, {"items": rows})
    return t.f.api("/command", t.b, intent(q), key(q))


class Carry(TestCase):
    def case(self, cls=spot.SpotDeliveries):
        t = cls()
        self.addCleanup(t.doCleanups)
        t.setUp()
        return t

    def test_split_transfer_preserves_both_origins_and_allocates_sale(self):
        t = self.case()
        t.match(".04", ask="1900")
        t.match(".06")
        bought = report(t)["items"]
        out = t.move(t.b, "funding", ".07", "ETH", "spot")
        self.assertEqual(report(t)["summary"]["cost"], "60")
        t.move(t.b, "margin:ETH", ".07", "ETH")
        back = t.move(t.b, "spot", ".07", "ETH", "margin:ETH")
        p = report(t)
        self.assertEqual(
            (p["summary"]["cost"], p["summary"]["known"], p["summary"]["realized"]),
            ("196", "0.1", None),
        )
        returned = p["items"][0]
        self.assertEqual(
            (
                returned["known"],
                returned["cost"],
                returned["carry"]["lots"],
                returned["carry"]["reference"],
            ),
            ("0.07", "136", 2, back["id"]),
        )
        lots = report(t, view="received", event=returned["seq"])
        self.assertEqual(lots["target"], returned)
        self.assertEqual(
            [x["origin"]["seq"] for x in lots["items"]], [r["seq"] for r in bought]
        )
        for r in lots["items"]:
            history = report(t, view="path", event=r["rank"])
            self.assertEqual(history["target"], r)
            self.assertEqual(
                [v["to"] for v in history["items"]], ["spot", "margin:ETH", "funding"]
            )
            self.assertEqual(history["items"][-1]["reference"], out["id"])
        t.credit(t.s, 170)
        t.move(t.s, "spot", 170)
        t.order(t.s, "buy", ".08", 2100)
        t.order(t.b, "sell", ".08", 2100)
        row = report(t, view="sales")["items"][0]
        self.assertEqual(
            (row["realized"], row["cost"], row["sources"]), ("12", "156", 3)
        )
        rows = report(t, view="sources", event=row["seq"])["items"]
        self.assertEqual([r["cost"] for r in rows], ["20", "76", "60"])
        self.assertEqual([r["seq"] for r in rows[:2]], [returned["seq"]] * 2)
        self.assertNotEqual(rows[0]["rank"], rows[1]["rank"])
        t.f.cli("audit-wallets")

    def test_single_credit_more_than_one_page_and_signed_cursors(self):
        t = self.case()
        for _ in range(22):
            t.match(".005")
        t.move(t.b, "funding", ".11", "ETH", "spot")
        t.move(t.b, "spot", ".11", "ETH")
        head = report(t)["items"][0]
        for v in ("received", "lots"):
            args = dict(view=v)
            if v == "received":
                args["event"] = head["seq"]
            page = report(t, **args)
            self.assertEqual((len(page["items"]), page["count"]), (20, 22))
            other = report(t, cursor=page["next"], **args)
            allparts = page["items"] + other["items"]
            self.assertEqual(len({i["seq"] for i in allparts}), 1)
            self.assertEqual(len({i["rank"] for i in allparts}), 22)
            self.assertEqual(sum(D(i["cost"]) for i in allparts), 220)
            report(t, t.s, want=422, cursor=page["next"], **args)
            report(t, want=422, view="history", cursor=page["next"])
        t.move(t.b, "funding", ".005", "ETH", "spot")
        report(t, want=422, cursor=page["next"], view="lots")

    def test_mixed_unknown_and_convert_to_funding_retains_only_known_subtotal(self):
        t = self.case(swap.Convert)
        t.funded()
        t.credit(t.a, ".01", native=True)
        pair = dict(swap.PAIR, receiveWallet="funding")
        bought = t.send(t.quote(pair=pair))
        amt = D(".01") + D(bought["receive"])
        t.move(t.a, "spot", str(amt), "ETH")
        x = report(t, t.a)
        self.assertEqual(
            (x["summary"]["unknown"], x["summary"]["known"], x["summary"]["cost"]),
            ("0.01", bought["receive"], "20"),
        )
        z = report(t, t.a, view="lots")
        self.assertEqual(
            [r["origin"]["wallet"] for r in z["items"]], ["funding", "funding"]
        )
        self.assertEqual([r["origin"]["cost"] for r in z["items"]], ["20", None])
        self.assertEqual(z["items"][0]["origin"]["reason"], "闪兑到账")
        t.audit()

    def test_route_paging_and_inherited_cost_rounding(self):
        t = self.case()
        t.fees(500, 1000)
        t.match(".1")
        for _ in range(11):
            t.move(t.b, "funding", ".0999", "ETH", "spot")
            t.move(t.b, "spot", ".0999", "ETH")
        z = report(t, view="lots")
        row = z["items"][0]
        self.assertEqual((row["origin"]["hops"], row["cost"]), (22, "200"))
        p = report(t, view="path", event=row["rank"])
        old = report(t, view="path", event=row["rank"], cursor=p["next"])
        trace = p["items"] + old["items"]
        self.assertEqual((len(trace), len(old["items"]), old["next"]), (22, 2, None))
        self.assertTrue(
            all(
                b["to"] == a["from"] and int(b["seq"]) < int(a["debit"])
                for a, b in zip(trace, trace[1:])
            )
        )
        report(t, want=422, view="path", event="1")
        t.move(t.b, "funding", ".0499", "ETH", "spot")
        t.move(t.b, "spot", ".01234567", "ETH")
        t.move(t.b, "spot", ".03755433", "ETH")
        items = report(t, view="lots")["items"]
        self.assertEqual(sum(D(r["cost"]) for r in items), D(200))
        self.assertEqual(
            items[1]["cost"],
            str(
                (D(200) * D(".01234567") / D(".0999")).quantize(
                    D(".00000001"), rounding="ROUND_DOWN"
                )
            ),
        )
        t.f.cli("audit-wallets")

    def test_split_batch_and_unpriced_credit_are_not_merged(self):
        t = self.case()
        t.match(".10")
        t.credit(t.b, ".03", native=True)
        batch(
            t,
            [
                leg("funding", "0.05", "ETH", "spot"),
                leg("margin:ETH", "0.05", "ETH", "spot"),
            ],
        )
        batch(
            t,
            [
                leg("spot", "0.08", "ETH", "funding"),
                leg("spot", "0.05", "ETH", "margin:ETH"),
            ],
        )
        p = report(t)
        self.assertEqual(
            (p["summary"]["cost"], p["summary"]["known"], p["summary"]["unknown"]),
            ("200", "0.1", "0.03"),
        )
        self.assertEqual(
            [(i["known"], i["cost"]) for i in p["items"][:2]],
            [("0.05", "100"), ("0.05", "100")],
        )
        t.f.cli("audit-wallets")

    def test_earn_roll_only_consumes_the_reward_and_redemption_keeps_old_purchase(self):
        t = self.case()
        f = t.f
        t.match(".4")
        original = report(t)["items"][0]
        t.credit(t.admin, 1, native=True)
        pid = f.cmd(
            t.admin,
            "earn_publish",
            **earn.terms(asset="ETH", cap="1", personal="1", bps=2000),
        )["product"]
        f.cmd(t.b, "earn_subscribe", **earn.deposit(pid, "0.2", "spot"))
        f.api("/command", t.b, enable(f, t.b, pid, "0.000001"), earn.key())
        shift_offer(f, pid)
        t.wait_for(lambda: len(f.api("/earn/history?op=reward", t.b)["items"]) > 0, 20)
        p = report(t)
        self.assertEqual((p["summary"]["known"], p["summary"]["cost"]), ("0.2", "400"))
        self.assertEqual(p["items"][0]["reason"], "活期奖励复投")
        sources = report(t, view="sources", event=p["items"][0]["seq"])
        self.assertEqual(sources["items"][0]["reason"], "活期奖励到账")
        self.assertIsNone(sources["items"][0]["cost"])
        f.cmd(t.b, "earn_redeem", product=pid, account="funding", amount="0.200001")
        t.move(t.b, "spot", "0.200001", "ETH")
        p = report(t)
        self.assertEqual((p["summary"]["known"], p["summary"]["cost"]), ("0.4", "800"))
        z = report(t, view="received", event=p["items"][0]["seq"])
        self.assertEqual(
            [i["origin"]["seq"] for i in z["items"]],
            [sources["items"][0]["seq"], original["seq"]],
        )
        self.assertEqual([i["cost"] for i in z["items"]], [None, "400"])
        f.cli("audit-wallets")

    def test_cancel_newer_withdrawal_first_restores_its_own_cost(self):
        t = self.case(payout.Withdrawals)
        f = t.f
        t.credit(t.user1, 700)
        t.move(t.user1, "spot", 700)
        seller, _, _ = t.user("basis-eth-maker")
        t.credit(seller, "1", native=True)
        t.move(seller, "spot", "1", "ETH")
        for price in (1800, 2000):
            t.order(seller, "sell", ".126", price)
            t.order(t.user1, "buy", ".126", price)
        t.move(t.user1, "funding", ".252", "ETH", "spot")
        pending = []
        for _ in range(2):
            if pending:
                # A fresh request must respect the real verification cooldown.
                t.challenge(asset="ETH", want=429)
                time.sleep(46)
            challenge = t.challenge(asset="ETH")
            t.action(challenge["item"], "confirm", t.proof(challenge), t.user1)
            pending.append(challenge["item"])
        t.action(pending[1], "decision", {"action": "cancel"}, t.user1)
        t.move(t.user1, "spot", ".126", "ETH")
        r = report(t, t.user1, view="lots")
        self.assertEqual(r["summary"]["cost"], "252")
        self.assertEqual(r["items"][0]["origin"]["hops"], 4)
        t.action(pending[0], "decision", {"action": "cancel"}, t.user1)
        t.move(t.user1, "spot", ".126", "ETH")
        self.assertEqual(report(t, t.user1)["summary"]["cost"], "478.8")
        f.cli("audit-wallets")

    def test_forged_transfer_link_is_not_used(self):
        t = self.case()
        t.match(".04")
        t.move(t.b, "funding", ".04", "ETH", "spot")
        t.move(t.b, "spot", ".04", "ETH")
        m = report(t)["items"][0]
        with closing(sqlite3.connect(t.f.db)) as db, db:
            db.execute("UPDATE movements SET ref='mismatch' WHERE seq=?", (m["seq"],))
        report(t, want=422)

    def test_fee_paid_in_base_then_futures_custody_keeps_exact_bnb_cost(self):
        t = self.case(bnb.BnbFees)
        t.rates("BNB")
        t.bnb(t.s)
        t.setting(t.b)
        t.order(t.s, "sell", ".4", 400, sym="BNB")
        t.order(t.b, "buy", ".4", 400, sym="BNB")
        before = report(t, asset="BNB")
        self.assertEqual(
            (before["summary"]["known"], before["summary"]["cost"]), ("0.3997", "160")
        )
        t.move(t.b, "futures", ".3997", "BNB", "spot")
        t.move(t.b, "spot", ".3997", "BNB", "futures")
        lots = report(t, asset="BNB", view="lots")
        self.assertEqual(
            (lots["summary"]["known"], lots["summary"]["cost"]), ("0.3997", "160")
        )
        path = report(t, asset="BNB", view="path", event=lots["items"][0]["rank"])
        self.assertEqual([x["from"] for x in path["items"]], ["futures", "spot"])
        t.audit()

    def test_margin_exit_sweep_returns_exact_cost(self):
        t = self.case(margin_exit.Exits)
        t.move(t.owner, "spot", 200)
        t.credit(t.book, 1, native=True)
        t.move(t.book, "spot", "1", "ETH")
        t.order(t.book, "sell", ".1", 2000)
        t.order(t.owner, "buy", ".1", 2000)
        t.move(t.owner, "margin:ETH", ".1", "ETH", "spot")
        t.post(t.quote(mode="close", settle="ETH", sweep=True))
        p = report(t, t.owner)
        self.assertEqual((p["summary"]["known"], p["summary"]["cost"]), ("0.1", "200"))
        self.assertEqual(p["items"][0]["reason"], "逐仓结算转入")
        self.assertEqual(p["items"][0]["carry"]["from"], "margin:ETH")
        t.audit()

    def test_automatic_maturity_restores_known_principal_and_separates_reward(self):
        t = self.case()
        t.match(".25")
        t.credit(t.admin, 1, native=True)
        pid = t.f.cmd(
            t.admin,
            "earn_publish",
            **earn.terms(asset="ETH", cap="1", personal="1", bps=2000),
        )["product"]
        t.f.cmd(t.b, "earn_subscribe", **earn.deposit(pid, "0.25", "spot"))
        shift_offer(t.f, pid, 86401)
        t.wait_for(lambda: not t.f.api("/earn", t.b)["products"])
        p = report(t)
        self.assertEqual((p["summary"]["known"], p["summary"]["cost"]), ("0.25", "500"))
        self.assertGreater(D(p["summary"]["unknown"]), 0)
        self.assertEqual(
            [r["reason"] for r in p["items"][:2]], ["活期奖励到账", "活期到期转回"]
        )
        self.assertEqual(p["items"][1]["carry"]["from"], "earn")
        t.f.cli("audit-wallets")

    def test_risk_topup_carries_paid_eth_without_realizing_a_sale(self):
        import test_margin_topups as topup

        t = self.case(topup.MarginTopups)
        t.long()
        t.credit(t.book, ".3", native=True)
        t.move(t.book, "spot", ".3", "ETH")
        t.move(t.owner, "spot", "600")
        t.order(t.book, "sell", ".3", 2000)
        t.order(t.owner, "buy", ".3", 2000)
        t.enable()
        t.set_mark("ETH", 1200)
        t.wait_for(lambda: len(t.ledger()) == 1)
        ledger = t.ledger()[0]
        paid = D(ledger["basePaid"])
        self.assertGreater(paid, D(".24"))
        before = report(t, t.owner)
        debit = before["items"][0]
        self.assertEqual(debit["reason"], "逐仓自动补仓划出")
        self.assertEqual(D(debit["cost"]), paid * 2000)
        self.assertIsNone(before["summary"]["realized"])
        t.move(t.owner, "margin:ETH", "1001")
        t.f.cmd(t.owner, "repay", symbol="ETH", asset="USDT", repayAll=True)
        t.move(t.owner, "spot", str(1 + paid), "ETH", "margin:ETH")
        s = report(t, t.owner)["summary"]
        self.assertEqual((s["known"], s["cost"], s["unknown"]), ("0.3", "600", "1"))
        t.f.cli("audit-wallets")

    def test_multi_wallet_debt_payment_only_removes_the_paid_lots(self):
        import test_wallet_repay as repayment

        t = self.case(repayment.BorrowerCase)
        f = t.f
        for who in (t.admin, t.b):
            f.cmd(who, "sandbox_trade_assets")
        f.cmd(t.admin, "fund_pool", asset="ETH", quantity="0.01")
        t.move(t.a, "margin:ETH", "120")
        t.borrow("ETH", "ETH", "0.01")
        t.move(t.b, "spot", "0.02", "ETH")
        t.move(t.a, "spot", "40")
        t.order(t.b, "sell", ".02", 2000)
        t.order(t.a, "buy", ".02", 2000)
        receipt = t.post(t.plan([repayment.select("ETH", "ETH")], ["spot"]))
        paid = D(receipt["items"][0]["paid"])
        result = report(t, t.a)
        debit = result["items"][0]
        self.assertEqual(debit["reason"], "多账户还款划出")
        self.assertEqual(D(debit["quantity"]), paid)
        self.assertEqual(D(debit["cost"]), paid * 2000)
        self.assertEqual(D(result["summary"]["cost"]) + D(debit["cost"]), 40)
        self.assertIsNone(result["summary"]["realized"])
        t.audit(1, 1)
