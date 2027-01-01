"""Reconstruct customer spot FIFO from matched orders and actual settlement journals."""

import sqlite3
from contextlib import closing
from decimal import Decimal as D
from unittest import TestCase
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

import test_bnb_fees as bnb
import test_convert as swap
import test_spot_deliveries as spot
from spot_delivery_fixture import before_deliveries


def report(t, token=None, want=200, asset="ETH", **params):
    return t.f.api(
        "/wallets/spot-basis?" + urlencode(dict(asset=asset, **params)),
        token or t.b,
        want=want,
    )


class Basis(TestCase):
    def case(self, cls=spot.SpotDeliveries):
        t = cls()
        self.addCleanup(t.doCleanups)
        t.setUp()
        return t

    def sell(self, t, q, price):
        t.move(t.s, "spot", str(D(q) * D(str(price))))
        t.order(t.s, "buy", q, price)
        return t.order(t.b, "sell", q, price)["id"]

    def test_two_purchase_prices_cancel_freeze_and_partial_sale(self):
        t = self.case()
        t.match(".04", ask="1900")
        t.match(".06", ask="2000")
        t.credit(t.s, 300)
        frozen = t.order(t.b, "sell", ".1", 2500)["id"]
        p = report(t)
        s = p["summary"]
        self.assertEqual(
            (s["total"], s["held"], s["free"], s["average"], s["cost"], s["known"]),
            ("0.1", "0.1", "0", "1960", "196", "0.1"),
        )
        self.assertEqual(
            (s["price"], s["floating"], s["realized"], p["count"]),
            ("2000", "4", None, 2),
        )
        t.f.cmd(t.b, "cancel_order", id=frozen)
        self.assertEqual(report(t)["items"], p["items"])
        sale = self.sell(t, ".07", 2100)
        x = report(t, view="sales")
        s = x["summary"]
        self.assertEqual(
            (
                s["saleCost"],
                s["proceeds"],
                s["realized"],
                s["sold"],
                s["total"],
                s["average"],
            ),
            ("136", "147", "11", "0.07", "0.03", "2000"),
        )
        r = x["items"][0]
        self.assertEqual((r["order"], r["realized"], r["sources"]), (sale, "11", 2))
        y = report(t, view="sources", event=r["seq"])
        self.assertEqual(y["target"], r)
        self.assertEqual(
            [(m["quantity"], m["cost"]) for m in y["items"]],
            [("0.03", "60"), ("0.04", "76")],
        )
        lot = report(t, view="lots")["items"][0]
        self.assertEqual(
            (lot["cost"], lot["quantity"], lot["initialCost"]), ("60", "0.03", "120")
        )
        t.f.cli("audit-wallets")
        t.totals()

    def test_unknown_incoming_and_transfer_consume_lots_without_pnl(self):
        t = self.case()
        t.credit(t.b, ".03", native=True)
        t.move(t.b, "spot", ".03", "ETH")
        t.match(".07")
        t.move(t.b, "funding", ".01", "ETH", "spot")
        self.assertEqual(report(t)["summary"]["unknown"], "0.02")
        t.credit(t.s, 200)
        self.sell(t, ".05", 1900)
        x = report(t)
        s = x["summary"]
        self.assertEqual(
            (
                s["sales"],
                s["unpriced"],
                s["unpricedProceeds"],
                s["priced"],
                s["realized"],
                s["proceeds"],
                s["cost"],
            ),
            (1, "0.02", "38", "0.03", "-3", "57", "80"),
        )
        self.assertEqual([i["kind"] for i in x["items"]], ["sell", "out", "buy", "in"])
        self.assertIsNone(x["items"][1]["realized"])
        self.assertIsNone(x["items"][1]["cost"])
        self.assertIsNone(report(t, t.s)["summary"]["realized"])
        t.move(t.b, "funding", ".04", "ETH", "spot")
        s = report(t)["summary"]
        self.assertEqual(
            (s["total"], s["average"], s["realized"], s["lots"]), ("0", None, "-3", 0)
        )

    def test_no_lot_when_buy_fee_completely_consumes_quantity(self):
        t = self.case()
        t.fees(1000000, 1000000)
        t.match(".01")
        y = report(t)
        s = y["summary"]
        self.assertEqual(
            (s["expense"], s["realized"], s["total"], s["lots"]), ("20", "-20", "0", 0)
        )
        self.assertEqual(
            (y["items"][0]["kind"], y["items"][0]["realized"]), ("expense", "-20")
        )
        self.assertEqual(report(t, t.s)["items"][0]["net"], "0")
        t.totals()

    def test_fees_and_realized_loss_only_take_net_qty_and_net_receipt(self):
        t = self.case()
        t.fees(500, 1000)
        t.match(".1")
        self.assertEqual(report(t)["summary"]["known"], "0.0999")
        self.assertEqual(report(t)["items"][0]["fee"], "0.0001")
        self.assertEqual(report(t, t.s)["items"][0]["net"], "199.9")
        t.credit(t.s, 200)
        self.sell(t, ".05", 2000)
        d = report(t)
        self.assertEqual((d["items"][0]["net"], d["items"][0]["fee"]), ("99.9", "0.1"))
        self.assertEqual(
            (d["summary"]["realized"], d["summary"]["known"]), ("-0.2001001", "0.0499")
        )
        t.totals()

    def test_bnb_discount_valued_once_bnb_debit_does_not_create_sale(self):
        t = self.case(bnb.BnbFees)
        for token in (t.b, t.s):
            t.bnb(token)
            t.setting(token)
        t.match()
        p = report(t)
        item = p["items"][0]
        self.assertEqual(
            (item["fee"], item["bnb"], item["bnbValue"], item["net"]),
            ("0", "0.000375", "0.15", "200.15"),
        )
        self.assertEqual(p["summary"]["average"], "2001.5")
        self.assertEqual(report(t, t.s)["items"][0]["net"], "199.925")
        s = report(t, asset="BNB")["summary"]
        self.assertEqual(
            (s["total"], s["unknown"], s["sales"]), ("0.999625", "0.999625", 0)
        )
        t.audit()

    def test_swap_both_directions_uses_booked_amounts(self):
        t = self.case(swap.Convert)
        t.funded()
        bought = t.send(t.quote())
        result = report(t, t.a)
        self.assertEqual(
            (result["items"][0]["swap"], result["summary"]["cost"]),
            (bought["id"], "20"),
        )
        sold = t.send(
            t.quote(
                ".005",
                pair={
                    "from": "ETH",
                    "to": "USDT",
                    "payWallet": "spot",
                    "receiveWallet": "funding",
                },
            )
        )
        x = report(t, t.a)
        self.assertEqual(x["items"][0]["kind"], "convertOut")
        self.assertEqual(sold["receive"], x["summary"]["proceeds"])
        self.assertEqual(D(x["summary"]["cost"]) + D(x["summary"]["saleCost"]), D(20))
        t.audit()

    def test_scope_signed_page_end_and_live_change(self):
        t = self.case()
        for _ in range(22):
            t.match(".005")
        p = report(t)
        self.assertEqual((len(p["items"]), p["count"]), (20, 22))
        more = report(t, cursor=p["next"])
        self.assertEqual((len(more["items"]), more["next"]), (2, None))
        rows = p["items"] + more["items"]
        self.assertEqual(len(set(v["seq"] for v in rows)), 22)
        self.assertEqual(
            report(t, t.admin, scope="platform", uid=t.buyer)["items"], p["items"]
        )
        report(t, t.support, want=403, scope="platform", uid=t.buyer)
        report(t, t.s, want=403, scope="platform", uid=t.buyer)
        report(t, want=403, uid=t.seller)
        report(t, want=422, view="sources", event=rows[0]["seq"])
        report(t, want=422, asset="XLAN")
        for query in (
            {"asset": "BTC"},
            {"view": "lots"},
            {"token": t.s},
            {"token": t.admin, "scope": "platform", "uid": t.buyer},
        ):
            report(t, want=422, cursor=p["next"], **query)
        t.credit(t.s, 220)
        self.sell(t, ".11", 2000)
        report(t, want=422, cursor=p["next"])
        sale = report(t)["items"][0]
        report(t, t.s, want=422, view="sources", event=sale["seq"])
        z = report(t, view="sources", event=sale["seq"])
        second = report(t, view="sources", event=sale["seq"], cursor=z["next"])
        self.assertEqual(z["target"], sale)
        self.assertEqual(
            {r["seq"] for r in rows}, {r["seq"] for r in z["items"] + second["items"]}
        )
        self.assertEqual(report(t)["summary"]["realized"], "0")

    def test_legacy_without_links_uses_only_exact_cash_and_never_guesses_order(self):
        t = self.case()
        t.match(".01")
        t.fees(0, 1000)
        buyer, _, _ = t.match(".01")
        t.f.stop()
        with closing(sqlite3.connect(t.f.db)) as db, db:
            before_deliveries(db)
        t.f.start()
        got = report(t)
        self.assertEqual([r["order"] for r in got["items"]], [buyer, None])
        self.assertEqual(
            (got["summary"]["cost"], got["summary"]["total"]), ("40", "0.01999")
        )

    def test_no_mark_keeps_receipt_and_cost_but_clears_unrealized(self):
        t = self.case()
        t.match(".025")
        prior = report(t)
        t.f.stop()
        t.f.env["INDEX_ORIGIN"] = "http://127.0.0.1:1"
        with closing(sqlite3.connect(t.f.db)) as db, db:
            db.execute("DELETE FROM spot_reference_samples WHERE symbol='ETH'")
        t.f.start()
        after = report(t)
        self.assertEqual(after["items"], prior["items"])
        s = after["summary"]
        self.assertEqual((s["known"], s["cost"], s["average"]), ("0.025", "50", "2000"))
        for key in ("value", "price", "priceAt", "floating"):
            self.assertIsNone(s[key])

    def test_partial_sale_mixed_fifo_to_last_atom_and_wallet_index(self):
        from pathlib import Path

        t = self.case()
        t.match(".01")
        t.credit(t.b, ".02", native=True)
        t.move(t.b, "spot", ".02", "ETH")
        t.match(".03")
        t.credit(t.s, 220)
        self.sell(t, ".04", 2050)
        result = report(t, view="sales")
        r = result["items"][0]
        self.assertEqual(
            (
                r["sources"],
                r["known"],
                r["cost"],
                r["net"],
                r["proceeds"],
                r["realized"],
            ),
            (3, "0.02", "40", "82", "41", "1"),
        )
        s = result["summary"]
        self.assertEqual(
            (s["unpriced"], s["unpricedProceeds"], s["cost"], s["known"]),
            ("0.02", "41", "40", "0.02"),
        )
        with closing(sqlite3.connect(t.f.db)) as db:
            query = (
                Path(__file__).resolve().parents[1] / "src/portfolio/basis.sql"
            ).read_text()
            plan = [
                r[3]
                for r in db.execute("EXPLAIN QUERY PLAN " + query, (t.buyer, "ETH"))
            ]
            self.assertTrue(
                all(
                    "SEARCH" in row or row in ("LEFT", "RIGHT", "MERGE (UNION ALL)")
                    for row in plan
                ),
                plan,
            )
            self.assertEqual(sum("wallet_journal_history" in row for row in plan), 6)
        t.f.cli("audit-wallets")

    def test_rejects_wallet_disagreement_and_invalid_args(self):
        t = self.case()
        t.match(".01")
        report(t, want=422, event="1")
        report(t, want=422, cursor="12.000")
        report(t, want=422, view="sources", event="01")
        report(t, want=422, view="other")
        path = "/wallets/spot-basis?asset=ETH&pocket=margin"
        req = Request(
            t.f.base + "/api" + path,
            headers=t.f.request_headers(path, "GET", token=t.b),
        )
        with self.assertRaises(HTTPError) as caught:
            urlopen(req, timeout=5)
        with caught.exception as response:
            self.assertEqual(response.code, 400)
            self.assertIn(b"pocket", response.read())
        with closing(sqlite3.connect(t.f.db)) as db, db:
            db.execute(
                "update wallets set free=free+1 where uid=? and wallet='spot' and asset='ETH'",
                (t.buyer,),
            )
        report(t, want=422)
