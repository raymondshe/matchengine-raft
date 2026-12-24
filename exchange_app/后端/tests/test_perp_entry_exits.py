"""Customer-authorized entry protection across the order book, fresh marks and two sessions."""

import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command as ledger


class EntryExits(ExpressCase):
    def setUp(self):
        super().setUp()
        self.long = self.trader("long")
        self.short = self.trader("short")
        self.maker = self.trader("maker")

    def tearDown(self):
        report = self.f.api("/positions/entry-exits/audit", self.admin)
        self.assertEqual(report["mismatches"], 0, report)
        super().tearDown()

    def trader(self, label):
        token, _, _ = self.user(label)
        self.credit(token, 400)
        self.move(token, "futures", 400)
        return token

    def place(self, t, side, size, price, **kw):
        return self.order(
            t, side, str(size), price, sym="SOL", venue="perp", leverage=3, **kw
        )

    def entry(
        self,
        *,
        t=None,
        side="buy",
        size="1",
        price="100",
        working="mark",
        take="105",
        stop="95",
        **kw,
    ):
        terms = {"workingType": working}
        if take:
            terms["takeProfit"] = take
        if stop:
            terms["stopLoss"] = stop
        body = dict(
            venue="perp",
            symbol="SOL",
            side=side,
            type="limit",
            quantity=str(size),
            price=str(price),
            leverage=3,
            entryExit=terms,
        )
        return self.f.cmd(t or self.long, "perp_entry_order", **{**body, **kw})

    def detail(self, oid, t=None):
        return self.f.api("/orders/receipt?order=" + oid, t or self.long)["detail"][
            "entryExit"
        ]

    def mark(self, px):
        self.f.prices["SOL"] = px
        self.wait_for(
            lambda: self.f.api("/market?venue=perp&symbol=SOL")["mark"]["price"]
            == str(px),
            40,
        )

    def test_primary_cap_partial_fill_uses_existing_lots_cancels_once_survives_restart(
        self,
    ):
        self.place(self.short, "sell", ".8", 100)
        self.place(self.long, "buy", ".8", 100)
        nonce = uuid.uuid4().hex
        parent = self.entry(nonce=nonce)
        oid = parent["id"]
        self.assertEqual(parent["entryExit"]["state"], "waiting")
        self.place(self.short, "sell", ".2", 100)
        armed = self.detail(oid)
        self.assertEqual(armed["state"], "armed")
        self.assertEqual(armed["quantity"], "1")
        self.assertEqual(armed["activation"]["price"], "100")
        self.f.cmd(self.long, "cancel_order", id=oid)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.detail(oid)["state"], "armed")
        self.assertEqual(self.entry(nonce=nonce), parent)
        self.place(self.maker, "buy", 1, 99)
        self.mark(105)
        self.wait_for(lambda: self.detail(oid)["state"] == "triggered")
        row = self.detail(oid)
        (a,) = row["attempts"]
        self.assertEqual(
            (a["leg"], a["filled"], a["price"], a["children"], a["fillSeq"]),
            ("takeProfit", "1", "105", 2, None),
        )
        self.assertFalse(row["stopLive"])
        lots = self.f.api(
            "/positions/entry-exits?id=" + oid + "&leg=takeProfit&limit=1", self.long
        )
        more = self.f.api(
            "/positions/entry-exits?id="
            + oid
            + "&leg=takeProfit&limit=1&before="
            + lots["next"],
            self.long,
        )
        self.assertEqual(
            {lots["items"][0]["filled"], more["items"][0]["filled"]}, {"0.2", "0.8"}
        )
        self.assertTrue(
            all(
                self.f.api("/orders/receipt?order=" + i["order"], self.long)["detail"][
                    "intent"
                ]
                == "close"
                for i in (lots["items"][0], more["items"][0])
            )
        )
        self.assertEqual(
            self.f.api("/positions/entry-exits?id=" + oid, self.short)["items"], []
        )
        self.f.api("/positions/entry-exits?scope=platform", self.support, want=403)
        self.assertEqual(
            self.f.api("/positions/entry-exits?scope=platform", self.admin)["items"][0][
                "id"
            ],
            oid,
        )

    def test_exact_trade_source_opposite_leg_survives_a_zero_fill(self):
        self.place(self.short, "sell", "1", 100)
        oid = self.entry(working="contract")["id"]
        self.mark(105)
        self.assertEqual(self.detail(oid)["attempts"], [])
        self.place(self.short, "sell", ".1", 105)
        self.place(self.maker, "buy", ".1", 105)
        miss = self.detail(oid)
        self.assertEqual(
            (miss["state"], miss["attempts"][0]["state"], miss["stopLive"]),
            ("armed", "expired", True),
        )
        self.place(self.maker, "buy", 1, "94.80")
        self.place(self.maker, "buy", ".1", 95)
        self.place(self.short, "sell", ".1", 95)
        result = self.detail(oid)
        tp, sl = result["attempts"]
        self.assertEqual(
            (result["state"], sl["filled"], sl["leg"], sl["price"]),
            ("triggered", "1", "stopLoss", "95"),
        )
        self.assertGreater(int(sl["fillSeq"]), int(tp["fillSeq"]))
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(
                db.execute(
                    "SELECT created*1000+subsecond_ms FROM fills WHERE seq=?",
                    (sl["fillSeq"],),
                ).fetchone()[0],
                sl["atMs"],
            )

    def test_rejected_terms_and_unfilled_ioc_do_not_leave_protection(self):
        baseline = self.wallet(self.long, "futures")
        for terms in (
            {"workingType": "mark", "takeProfit": "99"},
            {"workingType": "mark", "stopLoss": "95.005"},
            {"workingType": "contract"},
            {"workingType": "mark", "stopLoss": "95", "execution": "limit"},
        ):
            self.entry(entryExit=terms, want=422)
        self.entry(venue="spot", want=422)
        self.f.cmd(
            self.long,
            "order",
            venue="perp",
            symbol="SOL",
            side="buy",
            type="limit",
            quantity="1",
            price="100",
            entryExit={"workingType": "mark", "stopLoss": "95"},
            want=422,
        )
        self.assertEqual(self.wallet(self.long, "futures"), baseline)
        empty = self.entry(timeInForce="IOC")["entryExit"]
        self.assertEqual((empty["state"], empty["activation"]), ("expired", None))
        waiting = self.entry()
        self.f.cmd(self.long, "cancel_order", id=waiting["id"])
        self.assertEqual(self.detail(waiting["id"])["state"], "expired")
        self.assertEqual(self.wallet(self.long, "futures"), baseline)

    def test_open_remainder_reservations_and_market_short(self):
        self.place(self.long, "buy", "1", 100)
        parent = self.entry(
            t=self.short,
            side="sell",
            price="90",
            size="1",
            type="market",
            take="95",
            stop="105",
        )
        cid = self.f.api("/positions/risk?symbol=SOLUSDT", self.short)["selected"]["id"]
        self.place(self.short, "buy", ".4", 94, contract=cid, intent="close")
        self.place(self.maker, "sell", "1", 101)
        self.mark(95)
        result = self.detail(parent["id"], self.short)
        self.assertEqual(
            (result["attempts"][0]["state"], result["attempts"][0]["filled"]),
            ("partial", "0.6"),
        )
        self.assertEqual(
            self.f.api("/positions/risk?symbol=SOLUSDT", self.short)["selected"][
                "quantity"
            ],
            "0.4",
        )

    def test_cancel_is_private_and_idempotent_across_workers(self):
        parent = self.entry()
        oid = parent["id"]
        self.f.cmd(self.maker, "cancel_entry_exit", id=oid, want=422)
        sync = Barrier(2)
        nonce = uuid.uuid4().hex
        with second_service(self.f) as other:

            def cancel(inst):
                sync.wait()
                return inst.cmd(self.long, "cancel_entry_exit", id=oid, nonce=nonce)

            with ThreadPoolExecutor(2) as pool:
                rows = list(pool.map(cancel, (self.f, other)))
        self.assertEqual(rows[0], rows[1])
        self.place(self.short, "sell", 1, 100)
        self.assertEqual(self.detail(oid)["state"], "cancelled")

    def test_flat_position_never_rearms_on_unrelated_openings(self):
        parent = self.entry()
        self.place(self.short, "sell", 1, 100)
        l = self.f.api("/positions/risk?symbol=SOLUSDT", self.long)["selected"]["id"]
        self.place(self.short, "buy", 1, 100, intent="close", contract=l)
        self.place(self.long, "sell", 1, 100, intent="close", contract=l)
        self.assertEqual(self.detail(parent["id"])["state"], "expired")
        self.place(self.short, "sell", 1, 100)
        self.place(self.long, "buy", 1, 100)
        self.mark(105)
        self.assertEqual(self.detail(parent["id"])["attempts"], [])

    def test_immediate_mark_at_first_fill_before_later_fills_and_no_second_authorization(
        self,
    ):
        # Posted limit for a long is below mark. First execution both activates and observes the current mark.
        self.place(self.short, "sell", ".2", 96)
        self.place(self.short, "sell", ".8", 97)
        self.place(self.maker, "buy", 1, 95)
        oid = self.entry(price="98", take="99", stop="90")["id"]
        plan = self.detail(oid)
        self.assertEqual(plan["state"], "triggered")
        self.assertEqual(
            (plan["attempts"][0]["price"], plan["attempts"][0]["filled"]),
            ("100", "0.2"),
        )
        self.assertEqual(
            self.f.api("/positions/risk?symbol=SOLUSDT", self.long)["selected"][
                "quantity"
            ],
            "0.8",
        )
        self.assertEqual(ledger(self.f, "audit-entry-exits")["mismatches"], 0)

    def test_partial_parent_no_liquidity_protection_fee_pinned(self):
        def fee(revision, ppm):
            return self.f.cmd(
                self.admin,
                "set_trade_fees",
                venue="perp",
                symbol="SOL",
                expected=revision,
                makerPpm=ppm,
                takerPpm=ppm,
                reason="合约手续费回归",
            )

        v = fee("0", 1000)
        self.place(self.short, "sell", ".2", 100)
        parent = self.entry(feeRevision=v["revision"])
        fee(v["revision"], 5000)
        self.f.cmd(self.long, "cancel_order", id=parent["id"])
        self.place(self.maker, "buy", ".2", 99)
        self.mark(105)
        plan = self.detail(parent["id"])
        self.assertEqual(
            (plan["feeRevision"], plan["attempts"][0]["filled"]), (v["revision"], "0.2")
        )
        child = self.f.api(
            "/positions/entry-exits?id=" + parent["id"] + "&leg=takeProfit", self.long
        )["items"][0]["order"]
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(
                str(
                    db.execute(
                        "SELECT revision FROM trade_order_fees WHERE order_id=?",
                        (child,),
                    ).fetchone()[0]
                ),
                v["revision"],
            )

    def test_freeze_fok_and_all_order_actions(self):
        self.place(self.short, "sell", ".2", 100)
        failed = self.entry(timeInForce="FOK")["entryExit"]
        self.assertIsNone(failed["activation"])
        waiting = self.entry(price="96")["id"]
        quote = self.f.api(
            "/orders/cancel-all/quote",
            self.long,
            dict(wallet="futures", symbol="SOL", side="sell", category="conditions"),
        )
        self.f.cmd(
            self.long,
            "cancel_all_orders",
            nonce=quote["id"],
            authorization=quote["authorization"],
        )
        self.assertEqual(self.detail(waiting)["state"], "cancelled")
        self.assertEqual(
            self.f.api("/orders/receipt?order=" + waiting, self.long)["detail"][
                "state"
            ],
            "open",
        )
        active = self.entry()["id"]
        self.assertEqual(self.detail(active)["state"], "armed")
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.me(self.long)["user"]["id"],
            field="frozen",
            value=True,
            reason="测试冻结时停止开仓保护",
        )
        self.assertEqual(self.detail(active)["state"], "cancelled")
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.me(self.long)["user"]["id"],
            field="frozen",
            value=False,
            reason="测试结束",
        )
        active2 = self.entry(price="95", stop="92")["id"]
        quote = self.f.api("/positions/close-all/quote", self.long)
        self.f.cmd(
            self.long, "position_close_all", authorization=quote["authorization"]
        )
        self.assertEqual(self.detail(active2)["state"], "cancelled")
        self.assertEqual(ledger(self.f, "audit-close-all")["mismatches"], 0)
        self.assertEqual(ledger(self.f, "audit-cancel-orders")["mismatches"], 0)

    def test_partial_maker_self_prevention_and_noneligible_accounts(self):
        self.place(self.long, "sell", 1, 100)
        result = self.entry(selfTradePreventionMode="EXPIRE_TAKER")
        self.assertEqual(
            (result["entryExit"]["state"], result["entryExit"]["activation"]),
            ("expired", None),
        )
        self.f.api("/positions/entry-exits/audit", self.support, want=403)
        self.f.api("/positions/entry-exits/audit", self.long, want=403)
        self.f.api("/positions/entry-exits", want=401)

    def test_simultaneous_same_side_exits_each_get_distinct_available_size(self):
        self.place(self.short, "sell", "1", 100)
        ids = [self.entry(size=".5")["id"] for _ in range(2)]
        self.place(self.maker, "buy", "1", 104)
        self.mark(105)
        rows = [self.detail(id) for id in ids]
        self.assertEqual(
            [(r["state"], r["attempts"][0]["filled"]) for r in rows],
            [("triggered", "0.5"), ("triggered", "0.5")],
        )
        self.assertEqual(
            self.f.api("/positions/risk?symbol=SOLUSDT", self.long)["count"], 0
        )

    def test_pending_settlement_serializes_a_condition_only_portfolio_cancel(self):
        self.place(self.short, "sell", 1, 100)
        oid = self.entry()["id"]
        self.assertEqual(self.detail(oid)["state"], "armed")
        quote = self.f.api(
            "/orders/cancel-all/quote",
            self.long,
            dict(wallet="futures", symbol="SOL", side="all", category="conditions"),
        )
        # A scheduled, not-yet-due clearing slice, with no ordinary or manual exit orders open.
        with closing(sqlite3.connect(self.f.db)) as db, db:
            at, price = db.execute(
                "SELECT observed_ms,price FROM mark_samples WHERE symbol='SOL' ORDER BY observed_ms DESC LIMIT 1"
            ).fetchone()
            now = int(time.time() * 1000)
            run = db.execute(
                "INSERT INTO perp_risk_runs(symbol,observed_ms,mark,received_ms,started_ms,turn_ms,stage,track_trades) VALUES('SOL',?,?,?,?,?,'conditions',1)",
                (at, price, now, now, now + 60000),
            ).lastrowid
        self.f.cmd(
            self.long,
            "cancel_all_orders",
            nonce=quote["id"],
            authorization=quote["authorization"],
            want=503,
        )
        self.assertEqual(self.detail(oid)["state"], "armed")
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("UPDATE perp_risk_runs SET turn_ms=0 WHERE seq=?", (run,))
        self.wait_for(
            lambda: self.f.api("/market?venue=perp&symbol=SOL")["riskSettlement"][
                "stage"
            ]
            == "done"
        )
        self.f.cmd(
            self.long,
            "cancel_all_orders",
            nonce=quote["id"],
            authorization=quote["authorization"],
        )
        self.assertEqual(self.detail(oid)["state"], "cancelled")
