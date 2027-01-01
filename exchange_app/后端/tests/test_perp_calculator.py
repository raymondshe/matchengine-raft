"""Read-only isolated perpetual scenarios against the same matching engine and private balances."""

import sqlite3
from contextlib import closing
from decimal import ROUND_DOWN
from decimal import Decimal as D

from test_c2c_express import ExpressCase

PATH = "/positions/calculator"
CENT = D("0.01")
ATOM = D("0.00000001")


def opening(**args):
    return dict(
        dict(
            symbol="SOL",
            side="long",
            entry="100",
            leverage=10,
            sizeMode="quantity",
            size="1",
            openRole="maker",
            exitRole="taker",
            targetMode="price",
            target="105",
        ),
        **args,
    )


def closing_spec(lot, **args):
    return dict(
        dict(
            symbol="SOL",
            contract=lot,
            exitRole="taker",
            sizeMode="available",
            targetMode="price",
            target="105",
        ),
        **args,
    )


def fee(qty, price, ppm):
    return (qty * price * ppm / 1000000).quantize(ATOM, rounding=ROUND_DOWN)


class Scenarios(ExpressCase):
    sandbox = True

    def setUp(self):
        super().setUp()
        self.a, self.uid, _ = self.user("calc-long")
        self.b, _, _ = self.user("calc-short")
        self.c, _, _ = self.user("calc-book")
        for t in [self.a, self.b, self.c]:
            self.f.cmd(t, "sandbox_fund")
            self.move(t, "futures", 200)
        self.wait_for(
            lambda: (self.f.api("/market?venue=perp&symbol=SOL")["mark"] or {}).get(
                "fresh"
            )
        )
        self.policy = self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=200,
            takerPpm=500,
            expected="0",
        )

    def preview(self, spec, token=None, want=200):
        return self.f.api(PATH, token or self.a, spec, want=want)

    def post(self, t, side, q, p, **args):
        return self.order(t, side, q, p, venue="perp", sym="SOL", leverage=10, **args)

    def risk(self, t):
        return self.f.api("/positions/risk?symbol=SOLUSDT", t)["selected"]

    def open(self):
        self.post(self.a, "buy", 1, 100)
        self.post(self.b, "sell", 1, 100)
        return self.risk(self.a)["id"]

    def state(self):
        with closing(sqlite3.connect(self.f.db)) as db:
            return [
                db.execute("SELECT count(*) FROM " + name).fetchone()
                for name in (
                    "orders",
                    "contracts",
                    "fills",
                    "movements",
                    "commands",
                    "wallets",
                )
            ]

    def test_exact_reserve_to_open_partial_close_and_real_wallet_after_both_fees(self):
        before = self.state()
        q = self.preview(opening())
        self.assertEqual(self.state(), before)
        self.assertEqual(q["request"], opening())
        self.assertEqual(
            [
                q[k]
                for k in [
                    "free",
                    "hold",
                    "initialMargin",
                    "feeBuffer",
                    "openFee",
                    "exitFee",
                    "net",
                    "roi",
                ]
            ],
            ["200", "10.05", "10", "0.05", "0.02", "0.0525", "4.9275", "49.275"],
        )
        self.assertEqual(q["draft"]["intent"], "open")
        self.assertEqual(q["draft"]["price"], "100")
        self.post(self.a, "buy", 1, 100)
        self.assertEqual(self.wallet(self.a, "futures", field="held"), D(q["hold"]))
        self.post(self.b, "sell", 1, 100)
        risk = self.risk(self.a)
        self.assertEqual(q["liquidation"], risk["ownTrigger"])
        self.assertEqual(q["initialMargin"], risk["margin"])
        self.assertEqual(q["atMark"]["maintenance"], risk["valuation"]["maintenance"])
        lot = risk["id"]
        old = self.wallet(self.a, "futures")
        planned = self.preview(closing_spec(lot, sizeMode="quantity", size="0.4"))
        self.assertEqual(planned["draft"]["side"], "sell")
        self.assertEqual(planned["initialMargin"], "4")
        self.assertEqual(planned["openFee"], "0")
        self.assertEqual(planned["exitFee"], "0.021")
        self.assertEqual(planned["net"], "1.979")
        self.post(self.c, "buy", "0.4", 105)
        self.post(self.a, "sell", "0.4", 105, intent="close", contract=lot)
        self.assertEqual(
            self.wallet(self.a, "futures"),
            old + D(planned["initialMargin"]) + D(planned["net"]),
        )
        self.post(self.c, "buy", "0.6", 105)
        self.post(self.a, "sell", "0.6", 105, intent="close", contract=lot)
        self.assertEqual(self.wallet(self.a, "futures"), 200 + D(q["net"]))
        self.preview(closing_spec(lot), want=422)
        for name in ["audit-wallets", "audit-trade-fees", "audit-perp-closes"]:
            self.f.cli(name)

    def test_net_roi_breakeven_are_first_ticks_in_both_directions_and_on_fee_steps(
        self,
    ):
        count = self.state()
        for side, sign in [("long", 1), ("short", -1)]:
            for qty, entry in [(D("0.0567"), D("99.99")), (D("1.1234"), D("101.01"))]:

                def net(price):
                    return (
                        sign * qty * (price - entry)
                        - fee(qty, entry, 200)
                        - fee(qty, price, 500)
                    )

                for mode, n in [
                    ("net", "0"),
                    ("net", "0.00000001"),
                    ("net", "0.101"),
                    ("roi", "12.3456789"),
                    ("roi", "-8.23"),
                ]:
                    q = self.preview(
                        opening(
                            side=side,
                            entry=str(entry),
                            size=str(qty),
                            leverage=3,
                            targetMode=mode,
                            target=n,
                        )
                    )
                    goal = D(n) if mode == "net" else D(n) * D(q["initialMargin"]) / 100
                    exit = D(q["exit"])
                    be = D(q["breakEven"])
                    self.assertGreaterEqual(net(exit), goal)
                    self.assertLess(net(exit - sign * CENT), goal)
                    self.assertGreaterEqual(net(be), 0)
                    self.assertLess(net(be - sign * CENT), 0)
                    self.assertEqual(D(q["net"]), net(exit))
                    self.assertEqual(q["draft"]["side"], "buy" if sign > 0 else "sell")
        self.assertEqual(self.state(), count)

    def test_budget_all_five_leverages_and_coin_precision(self):
        for symbol in ["BTC", "ETH", "SOL", "BNB"]:
            q = self.preview(
                opening(symbol=symbol, entry="99.99", sizeMode="budget", size="20")
            )
            self.assertLessEqual(D(q["hold"]), 20)
            self.assertEqual([x["leverage"] for x in q["comparison"]], [1, 2, 3, 5, 10])
            for opt in q["comparison"]:
                req = opening(
                    symbol=symbol,
                    entry="99.99",
                    leverage=opt["leverage"],
                    sizeMode="available",
                )
                del req["size"]
                x = self.preview(req)
                self.assertEqual(x["quantity"], opt["maxQuantity"])
                self.assertLessEqual(D(x["hold"]), 200)
                req.update(sizeMode="quantity", size=str(D(x["quantity"]) + D(".0001")))
                y = self.preview(req)
                self.assertGreater(D(y["hold"]), 200)
                self.assertIsNone(y["draft"])
        self.assertIsNone(self.preview(opening(entry="200"))["draft"])
        self.assertIsNone(self.preview(opening(size="100"))["draft"])

    def test_closeable_owner_cap_and_counterparty_maintenance(self):
        lot = self.open()
        self.preview(closing_spec(lot), self.c, 422)
        self.preview(closing_spec(lot, side="long"), want=422)
        self.preview(closing_spec(lot, symbol="BTC"), want=422)
        self.preview(closing_spec(lot, targetMode="net", target="10"), want=422)
        self.preview(closing_spec(lot, targetMode="net", target="10"), self.b, 422)
        short = self.preview(closing_spec(lot, target="80"), self.b)
        self.assertEqual(
            (short["raw"], short["gross"], short["pairedAtExit"]), ("20", "10", True)
        )
        self.assertIsNone(short["draft"])
        self.assertEqual(short["paired"], self.risk(self.a)["ownTrigger"])
        self.assertEqual(short["liquidation"], self.risk(self.b)["ownTrigger"])
        plan = self.preview(closing_spec(lot, targetMode="net", target="9.95"), self.b)
        self.assertEqual(plan["draft"]["side"], "buy")
        self.assertLessEqual(D(plan["exit"]), D("90.01"))
        self.post(self.a, "sell", "0.7", 106, contract=lot, intent="close")
        self.preview(closing_spec(lot, sizeMode="quantity", size="0.3001"), want=422)
        q = self.preview(closing_spec(lot))
        self.assertEqual(
            [
                q[k]
                for k in ["positionQuantity", "closeable", "quantity", "initialMargin"]
            ],
            ["1", "0.3", "0.3", "3"],
        )
        self.assertEqual(q["liquidation"], self.risk(self.a)["ownTrigger"])
        self.assertEqual(q["draft"]["contract"], lot)

    def test_stale_mark_freeze_cooling_and_invalid_terms_are_read_only(self):
        self.preview(opening(), self.admin, 422)
        self.preview(opening(), self.support, 422)
        for invalid in [
            dict(entry="1.009"),
            dict(size="0.001"),
            dict(size="1.00001"),
            dict(leverage=4),
            dict(target="0"),
            dict(targetMode="net", target="-50"),
            dict(target="100.002"),
            dict(openRole="taker2"),
            dict(owner="other"),
            dict(sizeMode="available"),
            dict(entry="1000000000", size="1000000000"),
            dict(targetMode="roi", target="NaN"),
        ]:
            self.preview(opening(**invalid), want=422)
        lot = self.open()
        before = self.state()
        p = self.f.api(
            "/trading/cooling/preview", self.a, dict(market="futures", days=1)
        )
        self.f.cmd(self.a, "trade_cooling", terms=p["terms"], stamp=p["stamp"])
        self.assertIn("冷静期", self.preview(opening())["unavailable"])
        self.assertIsNotNone(self.preview(closing_spec(lot))["draft"])
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="合约试算账户保护",
        )
        self.assertIsNone(self.preview(closing_spec(lot))["draft"])
        self.assertEqual(self.state()[:4], before[:4])
        self.f.perp_times["SOL"] = 1
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DELETE FROM mark_samples WHERE symbol='SOL'")
        q = self.preview(opening(), self.b)
        self.assertEqual(q["net"], "4.9275")
        self.assertIsNone(q["draft"])
        self.assertIsNone(q["band"])
        self.assertIsNone(q["mark"])
