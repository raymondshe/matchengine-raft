"""Reconcile actual conditional fills with the quote, not a hypothetical whole-position fill."""

import sqlite3
from contextlib import closing
from decimal import Decimal as D
from unittest import TestCase

import test_exit_targets as quoted
import test_perp_bnb_fees as discounted
from test_ledger_recovery import command
from test_position_exits import leg


class Review(TestCase):
    def setUp(self):
        t = self.t = quoted.Targets()
        self.addCleanup(t.doCleanups)
        t.setUp()
        self.f = t.f

    def current(self, plan, t=None):
        return self.f.api("/positions/exits?strategy=all&id=" + plan, t or self.t.a)[
            "items"
        ][0]

    def summary(self, plan, t=None):
        t = t or self.t.a
        order = self.current(plan, t)["order"]
        s = self.f.api("/orders/receipt?order=" + order["id"], t)["detail"][
            "closeSettlement"
        ]
        path = "/positions/exits/fills?plan=" + plan + "&limit=1"
        page = self.f.api(path, t)
        self.assertEqual(s, page["closeSettlement"])
        self.assertEqual(
            s, self.f.api(path + "&scope=platform", self.t.admin)["closeSettlement"]
        )
        self.f.api(path + "&scope=platform", self.t.support, want=403)
        if page["next"]:
            self.assertEqual(
                s,
                self.f.api(path + "&before=" + str(page["next"]), t)["closeSettlement"],
            )
        if s["quantity"] != "0":
            r = s["exitReview"]
            self.assertEqual(r["order"], order["id"])
            self.assertEqual(r["plan"], plan)
            self.assertEqual(
                D(r["net"]), D(s["walletChange"]) - D(s["margin"]) - D(r["bnbValue"])
            )
            self.assertEqual(
                D(s["realizedPnl"]),
                sum(
                    D(r[k])
                    for k in (
                        "linePnl",
                        "referenceEffect",
                        "executionEffect",
                        "settlementEffect",
                    )
                ),
            )
            if "estimate" in r:
                x = r["estimate"]
                self.assertEqual(D(x["difference"]), D(r["net"]) - D(x["netAtFilled"]))
                self.assertEqual(
                    D(x["difference"]),
                    D(x["entryEffect"])
                    + D(r["referenceEffect"])
                    + D(r["executionEffect"])
                    + D(r["settlementEffect"])
                    + D(s["insurance"])
                    + D(x["feeEffect"]),
                )
        return s

    def test_only_filled_quantity_exact_amounts_and_support_scope(self):
        t = self.t
        plan = t.send(t.body(t.quote(target="4"), t.quote("stopLoss", "-1")))["id"]
        t.post(t.c, "buy", "0.4", "103.5")
        t.post(t.c, "buy", "0.2", "103")
        t.mark(105)
        order = self.current(plan)["order"]["id"]
        s = self.summary(plan)
        r = s["exitReview"]
        self.assertEqual(
            (s["quantity"], s["count"], s["averagePrice"]), ("0.6", "2", "103.33333333")
        )
        self.assertEqual(
            (
                r["trigger"],
                r["observed"],
                r["linePnl"],
                r["referenceEffect"],
                r["executionEffect"],
                r["net"],
            ),
            ("104.06", "105", "2.436", "0.564", "-1", "1.969"),
        )
        self.assertEqual(
            r["estimate"],
            dict(
                quantity="1",
                entry="100",
                net="4.00797",
                takerPpm=500,
                feeAtFilled="0.031218",
                netAtFilled="2.404782",
                entryEffect="0",
                feeEffect="0.000218",
                difference="-0.435782",
            ),
        )
        key = dict(type="order", id=order)
        self.f.api("/tickets/receipt", t.c, key, want=422)
        self.f.api("/positions/exits/fills?plan=" + plan, t.c, want=422)
        ticket = self.f.cmd(t.a, "ticket", receipt=key, body="请核对本单成交差异")["id"]
        current = self.f.api("/tickets/" + ticket + "/messages", t.a)["caseReceipt"]
        self.assertEqual(current["initial"]["closeSettlement"], s)
        self.assertEqual(current["current"]["closeSettlement"], s)
        self.assertFalse(
            {"stamp", "owner", "triggerSeal", "positionMargin", "contract", "closeable"}
            & r.keys()
        )
        self.f.cli("audit-support")
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE support_cases SET snapshot=json_set(snapshot,'$.closeSettlement.exitReview.executionEffect','999') WHERE ticket=?",
                (ticket,),
            )
        command(self.f, "audit-support", ok=False)

    def test_short_adverse_execution_when_avg_above_trigger(self):
        t = self.t
        plan = t.send(t.body(t.quote(t=t.b)), t.b)["id"]
        t.post(t.c, "sell", "1", "98.5")
        t.mark(97)
        r = self.summary(plan, t.b)["exitReview"]
        self.assertEqual(
            (
                r["side"],
                r["trigger"],
                r["referenceEffect"],
                r["executionEffect"],
                r["net"],
            ),
            ("short", "97.95", "0.95", "-1.5", "1.45075"),
        )
        self.assertLess(D(r["estimate"]["difference"]), 0)

    def test_passive_renewal_uses_new_entry_and_original_verified_target(self):
        t = self.t
        plan = t.send(t.body(t.quote(target="4"), followPosition=True))["id"]
        t.post(t.c, "sell", "0.6", 101)
        t.post(t.b, "buy", "0.6", 101, intent="close", contract=t.lot)
        family = self.f.api("/positions/exits?family=" + plan, t.a)["items"]
        self.assertEqual(len(family), 2)
        child = next(row["id"] for row in family if row["id"] != plan)
        t.post(t.c, "buy", 1, 104)
        t.mark(105)
        original = self.summary(plan)["exitReview"]
        self.assertFalse(original["carried"])
        r = self.summary(child)["exitReview"]
        self.assertTrue(r["carried"])
        self.assertEqual(
            (r["entry"], r["estimate"]["entry"], r["estimate"]["entryEffect"]),
            ("101", "100", "-0.6"),
        )
        self.f.cli("audit-exit-coverage")

    def test_manual_opposite_leg_and_support_snapshot_before_later_fill(self):
        t = self.t
        plan = t.send(t.body(t.quote("stopLoss", "-1"), takeProfit=leg(103, 102)))["id"]
        t.post(t.c, "buy", "0.2", 102)
        t.mark(104)
        s = self.summary(plan)
        self.assertNotIn("estimate", s["exitReview"])
        order = self.current(plan)["order"]["id"]
        ticket = self.f.cmd(
            t.a, "ticket", receipt=dict(type="order", id=order), body="平仓量核对"
        )["id"]
        t.post(t.c, "buy", "0.8", 102)
        card = self.f.api("/tickets/" + ticket + "/messages", t.a)["caseReceipt"]
        self.assertEqual(card["initial"]["closeSettlement"], s)
        self.assertEqual(card["current"]["closeSettlement"], self.summary(plan))
        self.assertEqual(
            (s["quantity"], card["current"]["closeSettlement"]["quantity"]),
            ("0.2", "1"),
        )
        self.f.cli("audit-support")

    def test_trailing_final_stop_and_no_liquidity(self):
        t = self.t
        plan = self.f.cmd(
            t.a,
            "position_exit",
            strategy="trailing",
            symbol="SOL",
            contract=t.lot,
            sizeMode="fixed",
            quantity="0.4",
            workingType="mark",
            callbackRate="2",
        )["id"]
        t.mark(105)
        t.post(t.c, "buy", "0.4", "102.5")
        t.mark(102)
        s = self.summary(plan)
        r = s["exitReview"]
        self.assertEqual(
            (r["leg"], r["trigger"], r["observed"], r["executionEffect"]),
            ("trailingStop", "102.9", "102", "0.2"),
        )
        empty = t.send(t.body(t.quote(target="3")))["id"]
        t.mark(106)
        failed = self.current(empty)
        self.assertEqual(
            (failed["state"], failed["order"], failed["observedPrice"]),
            ("expired", None, "106"),
        )
        self.assertIn("对手单", failed["reason"])
        self.f.api("/positions/exits/fills?plan=" + empty, t.a, want=422)
        # FOK records the child with zero fill. Neither path reports made-up PnL.
        limit = self.f.cmd(
            t.a,
            "position_exit",
            contract=t.lot,
            symbol="SOL",
            workingType="mark",
            sizeMode="all",
            expectedLatest=empty,
            takeProfit=dict(
                trigger="107", execution="limit", price="106", timeInForce="FOK"
            ),
        )["id"]
        t.mark(107)
        s = self.summary(limit)
        self.assertEqual((s["quantity"], s["count"]), ("0", "0"))
        self.assertNotIn("exitReview", s)

    def test_invalid_original_quote_cannot_produce_a_comparison(self):
        t = self.t
        plan = t.send(t.body(t.quote()))["id"]
        t.post(t.c, "buy", 1, 102)
        t.mark(103)
        path = "/positions/exits/fills?plan=" + plan
        self.f.api(path, t.a)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER exit_estimate_keep")
            db.execute(
                "UPDATE commands SET result=json_set(result,'$.triggerEstimates.takeProfit.net','1000') WHERE json_extract(result,'$.id')=?",
                (plan,),
            )
        self.f.api(path, t.a, want=422)


class BnbReview(TestCase):
    def test_recorded_bnb_rates_only_and_no_double_debit(self):
        t = discounted.FuturesBnbFees()
        self.addCleanup(t.doCleanups)
        t.setUp()
        f = t.f
        t.fund(t.long, 100)
        t.bnb(t.long, t.uid)
        t.post(t.long, "buy", 1)
        t.post(t.short, "sell", 1)
        t.setting(t.long)
        lot = f.api("/positions/risk?symbol=SOLUSDT", t.long)["selected"]["id"]
        s = dict(
            symbol="SOL",
            contract=lot,
            exitRole="taker",
            sizeMode="available",
            targetMode="net",
            target="2",
            triggerLeg="takeProfit",
            triggerSource="mark",
        )
        e = f.api("/positions/calculator", t.long, s)["triggerEstimate"]
        p = f.cmd(
            t.long,
            "position_exit",
            strategy="targetFixed",
            symbol="SOL",
            contract=lot,
            feeRevision=e["terms"]["feeRevision"],
            workingType="mark",
            sizeMode="all",
            takeProfit=leg(e["terms"]["trigger"]),
            triggerEstimates=dict(takeProfit=e),
        )
        t.post(t.maker, "buy", 1, 102)
        f.prices["SOL"] = 103
        t.wait_for(
            lambda: (
                f.api("/positions/exits?id=" + p["id"], t.long)["items"][0]["state"]
                == "triggered"
            ),
            35,
        )
        path = "/positions/exits/fills?plan=" + p["id"]
        summary = f.api(path, t.long)["closeSettlement"]
        self.assertEqual(
            (summary["walletChange"], summary["fee"], summary["bnbFee"]),
            ("12", "0", "0.00011475"),
        )
        self.assertEqual(summary["exitReview"]["bnbValue"], "0.0459")
        self.assertEqual(summary["exitReview"]["net"], "1.9541")
        f.prices["BNB"] = 450
        f.stop()
        f.start()
        self.assertEqual(f.api(path, t.long)["closeSettlement"], summary)
        t.audit()
