"""Real isolated perpetual books and private signed scenario analysis."""

import json
import sqlite3
from contextlib import closing
from decimal import Decimal as D
from unittest import TestCase

import test_group_reduce as reduction
import test_leverage_batches as batch

PATH = "/positions/exposure"


def moved(bps=-1000):
    return {"kind": "move", "bps": bps}


def mark(price, symbol="SOL"):
    return {"kind": "price", "symbol": symbol, "price": price}


def detail(side="long", page=0, filter="all", symbol="SOL"):
    return dict(symbol=symbol, side=side, filter=filter, page=page)


def report(t, who=None, want=200, **body):
    return t.f.api(PATH, who or t.a, body, want=want)


def group(r, side="long", sym="SOL"):
    return next(x for x in r["groups"] if x["side"] == side and x["symbol"] == sym)


class Exposure(TestCase):
    def case(self, cls=batch.BatchCase):
        t = cls()
        self.addCleanup(t.doCleanups)
        t.setUp()
        return t

    def test_opposite_exposures_not_netted_for_liquidation_and_no_ledger_mutation(self):
        t = self.case()

        def amounts():
            with closing(sqlite3.connect(t.f.db)) as db:
                return [
                    db.execute("select * from " + tbl + " order by 1,2").fetchall()
                    for tbl in [
                        "orders",
                        "fills",
                        "contracts",
                        "movements",
                        "wallets",
                        "position_margin_terms",
                        "exit_plans",
                    ]
                ]

        before = amounts()
        p = report(t, scenario=moved(), detail=detail())
        self.assertEqual(len(p["groups"]), 2)
        g = group(p)
        self.assertEqual(
            (g["entry"], g["quantity"], g["mark"], g["assumed"], g["margin"]),
            ("100", "1", "100", "90", "10"),
        )
        self.assertEqual(g["leverages"], {"10": 1})
        total = p["total"]
        self.assertEqual(
            (total["count"], total["margin"], total["unpriced"]), (2, "60", 0)
        )
        self.assertEqual(
            (total["live"]["notional"], total["live"]["net"], total["live"]["pnl"]),
            ("200", "0", "0"),
        )
        self.assertEqual(
            (
                total["trial"]["pnl"],
                total["trial"]["maintenance"],
                total["trial"]["critical"],
            ),
            ("0", "0.9", 1),
        )
        r = p["items"][0]
        self.assertEqual(
            (r["id"], r["trial"]["level"], r["trial"]["equity"], r["trial"]["ratio"]),
            (t.buy, "critical", "0", None),
        )
        self.assertEqual(
            (group(p, "short")["trial"]["critical"], group(p, "short")["trial"]["pnl"]),
            (0, "10"),
        )
        self.assertNotIn(t.other, json.dumps(p))
        self.assertNotIn("seller", json.dumps(p))
        self.assertEqual(before, amounts())
        t.f.cli("audit-wallets")

    def test_exact_risk_boundaries_capped_pnl_and_direction_filters(self):
        t = self.case()
        p = report(t, detail=detail())
        bound = p["items"][0]["boundary"]
        live = t.f.api("/positions/risk?symbol=SOLUSDT&selected=" + t.buy, t.a)[
            "selected"
        ]
        self.assertEqual(bound, live["ownTrigger"])
        at = report(t, scenario=mark(bound), detail=detail(filter="critical"))
        self.assertEqual(at["matches"], 1)
        warning = report(t, scenario=mark("90.8"), detail=detail(filter="watch"))
        r = warning["items"][0]
        self.assertEqual(
            (r["trial"]["level"], r["trial"]["ratio"]), ("warning", "56.75")
        )
        self.assertEqual(
            report(t, scenario=mark("90.8"), detail=detail(filter="critical"))[
                "matches"
            ],
            0,
        )
        low = report(t, scenario=mark("50"), detail=detail())
        self.assertEqual(
            (low["items"][0]["trial"]["pnl"], low["items"][0]["trial"]["equity"]),
            ("-10", "-40"),
        )
        self.assertEqual(group(low, "short")["trial"]["pnl"], "20")
        self.assertEqual(group(low, "short")["trial"]["paired"], 1)
        self.assertEqual(low["total"]["trial"]["pnl"], "10")
        self.assertEqual(
            report(
                t, scenario=mark("50"), detail=detail(side="short", filter="paired")
            )["matches"],
            1,
        )

    def test_close_lock_leverage_and_frozen_change_invalidate_old_report(self):
        t = self.case()
        first = report(t)
        order = t.order(
            t.a,
            "sell",
            ".35",
            "105",
            sym="SOL",
            venue="perp",
            intent="close",
            contract=t.buy,
        )["id"]
        report(t, snapshot=first["snapshot"], want=422)
        current = report(t, detail=detail(filter="locked"))
        self.assertEqual(
            (group(current)["locked"], group(current)["available"]), ("0.35", "0.65")
        )
        self.assertEqual(
            (current["matches"], current["items"][0]["available"]), (1, "0.65")
        )
        t.f.cmd(t.a, "cancel_order", id=order)
        report(t, snapshot=current["snapshot"], want=422)
        t.send(t.plan(5, contracts=[t.buy]))
        report(t, snapshot=first["snapshot"], want=422)
        more = report(t, scenario=moved())
        self.assertEqual(group(more)["margin"], "20")
        self.assertEqual(group(more)["trial"]["critical"], 0)
        t.f.cmd(
            t.admin,
            "user_control",
            target=t.uid,
            field="frozen",
            value=True,
            reason="持仓风险联调",
        )
        report(t, snapshot=more["snapshot"], scenario=moved(), want=422)
        self.assertTrue(report(t)["restricted"])

    def test_paging_pins_a_price_but_cannot_cross_role_user_or_scenario(self):
        t = self.case()
        for _ in range(22):
            t.open_pair("buy", 5, "0.1")
        base = report(t, scenario=moved(), detail=detail())
        self.assertEqual(
            (base["matches"], base["more"], len(base["items"])), (23, True, 20)
        )
        self.assertEqual(base["items"][0]["id"], t.buy)
        snap = base["snapshot"]
        t.f.prices["SOL"] = 101
        t.wait_for(
            lambda: t.f.api("/market?venue=perp&symbol=SOL")["mark"]["price"] == "101"
        )
        last = report(t, scenario=moved(), snapshot=snap, detail=detail(page=1))
        self.assertEqual(last["total"], base["total"])
        self.assertEqual(group(last)["mark"], "100")
        self.assertEqual(group(report(t))["mark"], "101")
        self.assertEqual(len({r["id"] for r in base["items"] + last["items"]}), 23)
        self.assertEqual((last["more"], len(last["items"])), (False, 3))
        report(t, scenario=moved(), snapshot=snap, detail=detail(page=2), want=422)
        report(t, scenario=moved(), detail=detail(page=1), want=422)
        report(t, scenario=moved(-900), snapshot=snap, want=422)
        report(t, scenario=moved(), snapshot=snap + "0", want=422)
        report(t, t.b, scenario=moved(), snapshot=snap, want=422)
        report(
            t,
            t.admin,
            scope="platform",
            uid=t.uid,
            scenario=moved(),
            snapshot=snap,
            want=422,
        )

    def test_admin_and_support_separation_malformed_inputs_and_empty_account(self):
        t = self.case()
        r = report(t, t.admin, scope="platform", uid=t.uid, detail=detail())
        self.assertEqual(
            (r["owner"], r["scope"], r["items"][0]["id"]), (t.uid, "platform", t.buy)
        )
        for token in (t.support, t.b):
            report(t, token, scope="platform", uid=t.uid, want=403)
        report(t, t.admin, want=403)
        report(t, t.b, uid=t.uid, want=403)
        t.f.api(PATH, data={}, want=401)
        for opt in (
            moved(0),
            moved(-10000),
            moved(10001),
            mark("-1"),
            mark("0"),
            mark("1e2"),
            mark("0.123456789"),
            mark("123", "XLAN"),
        ):
            report(t, scenario=opt, want=422)
        report(t, detail=detail("both"), want=422)
        report(t, detail=detail(filter="bad"), want=422)
        guest, _, _ = t.user("fresh-view")
        x = report(t, guest)
        self.assertEqual((x["groups"], x["total"]["live"], x["items"]), ([], None, []))
        report(t, guest, detail=detail(), want=422)

    def test_absent_symbol_does_not_poison_other_marks_or_claim_complete_total(self):
        t = self.case()
        for token, side in ((t.a, "buy"), (t.b, "sell")):
            t.order(token, side, ".02", 2000, sym="ETH", venue="perp", leverage=5)
        trial = report(t, scenario=mark("89"))
        self.assertEqual(group(trial, sym="ETH")["assumed"], "2000")
        t.f.perp_times["SOL"] = 1
        with closing(sqlite3.connect(t.f.db)) as db, db:
            db.execute("DELETE FROM mark_samples WHERE symbol='SOL'")
        p = report(t, scenario=moved(), detail=detail())
        self.assertEqual(p["total"]["unpriced"], 2)
        self.assertIsNone(p["total"]["live"])
        self.assertIsNone(p["total"]["trial"])
        self.assertIsNone(p["items"][0]["trial"])
        self.assertEqual(group(p, sym="ETH")["trial"]["pnl"], "-4")
        self.assertEqual(group(p)["available"], "1")

    def test_weighted_average_and_real_signed_reduction_invalidate_the_snapshot(self):
        t = self.case(reduction.GroupReduce)
        t.start()
        t.order_at(t.a, "buy", 2, 103)
        t.order_at(t.b, "sell", 2, 103)
        result = report(t, detail=detail(), scenario=moved(200))
        g = group(result)
        self.assertEqual(
            (g["quantity"], g["entry"], g["live"]["pnl"], g["trial"]["pnl"]),
            ("3", "102", "-6", "0"),
        )
        original = t.groups()[("SOL", "long")]
        self.assertEqual(
            (g["available"], g["locked"]), (original["available"], original["locked"])
        )
        t.order_at(t.m, "buy", 1, 100)
        t.submit(t.preview(quantity="1"))
        report(t, scenario=moved(200), snapshot=result["snapshot"], want=422)
        new = report(t)
        self.assertEqual((group(new)["entry"], group(new)["quantity"]), ("103", "2"))
        self.assertEqual(D(group(new)["live"]["pnl"]), D("-6"))
        t.f.cli("audit-wallets")
