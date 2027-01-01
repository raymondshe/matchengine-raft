"""Tiered exits run through real perpetual fills, risk checks, settlement and handoffs."""

import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
from urllib.parse import urlencode

import test_c2c_express as express
import test_exit_coverage as base
from test_c2c_incoming import second_service
from test_order_limits import counts, rules, snapshot
from test_position_exits import leg


def levels():
    return [
        dict(quantity=q, takeProfit=leg(tp), stopLoss=leg(sl))
        for q, tp, sl in [(".2", 103, 97), (".3", 105, 96), (".5", 108, 95)]
    ]


class Ladder(express.ExpressCase):
    place = base.Coverage.place
    mark = base.Coverage.mark
    trader = base.Coverage.trader
    open = base.Coverage.open
    passive = base.Coverage.passive
    protect = base.Coverage.protect
    family = base.Coverage.family

    def setUp(self):
        super().setUp()
        self.long, self.short, self.other = [
            self.trader(n) for n in ("tier-owner", "short", "peer")
        ]
        self.origin = self.open(self.long, self.short)

    def current(self, t=None, cid=None):
        return self.f.api(
            "/positions/risk?symbol=SOLUSDT&selected=" + (cid or self.origin),
            t or self.long,
        )

    def draft(self, t=None, cid=None, protect=False, **change):
        r = self.current(t, cid)
        s = r["exitLadder"]
        v = dict(
            kind="position_exit",
            symbol="SOL",
            contract=cid or self.origin,
            strategy="ladder",
            workingType="mark",
            levels=levels(),
            priceProtect=protect,
            feeRevision=r["feeSchedule"]["revision"],
            expectedLadder=s["version"],
            replaceLevels=[x["id"] for x in s["levels"]],
            followPosition=True,
        )
        if protect:
            v["ruleRevision"] = r["exitPriceProtection"]["revision"]
        return {**v, **change}

    def post(self, v, t=None, key=None, want=200, server=None):
        return (server or self.f).api(
            "/command", t or self.long, v, key or uuid.uuid4().hex, want=want
        )

    def group(self, id, t=None, want=200, **params):
        q = urlencode({"ladder": id, **params})
        r = self.f.api("/positions/exits?" + q, t or self.long, want=want)
        return r["items"] if want == 200 else r

    def audit(self, n):
        r = base.Coverage.audit(self)
        self.assertEqual(r["ladders"], n, r)
        self.assertEqual(
            self.f.api("/orders/limits/audit", self.admin)["mismatches"], 0
        )
        self.f.cli("audit-perp-closes")
        self.f.cli("audit-wallets")
        return r

    def test_independent_triggers_oco_and_private_history(self):
        r = self.post(self.draft())
        id = r["id"]
        self.assertEqual(r["orderCapacity"]["additional"], counts(6, 6))
        self.assertEqual(len(self.group(id)), 3)
        self.assertEqual(self.group(id, self.short), [])
        self.group(id, self.support, 403, scope="platform")
        self.assertEqual(self.group(id, self.admin, scope="platform"), self.group(id))
        self.assertIsNone(self.current()["exitPlan"])
        self.place(self.other, "buy", ".2", 103)
        self.mark(103)
        p3, p2, p1 = self.group(id)
        self.assertEqual(
            (p1["leg"], p1["order"]["filled"], p2["state"], p3["state"]),
            ("takeProfit", "0.2", "armed", "armed"),
        )
        self.assertEqual(self.current()["selected"]["quantity"], "0.8")
        self.place(self.other, "buy", ".3", 96)
        self.mark(96)
        p3, p2, p1 = self.group(id)
        self.assertEqual(
            (p2["leg"], p2["order"]["filled"], p3["state"]),
            ("stopLoss", "0.3", "armed"),
        )
        self.assertEqual(self.current()["selected"]["quantity"], "0.5")
        self.place(self.other, "buy", ".5", 108, want=422)
        self.mark(100)
        self.place(self.other, "buy", ".5", 108)
        self.mark(108)
        self.assertIsNone(self.current()["selected"])
        self.assertEqual(self.group(id)[0]["order"]["filled"], "0.5")
        self.assertEqual(self.audit(1)["active"], 0)

    def test_passive_transfers_partition_every_level_then_cancel_family(self):
        group = self.post(self.draft(protect=True))["id"]
        self.passive(size=".7")
        rows = self.group(group)
        self.assertEqual(len(rows), 5)
        child = rows[0]["contract"]
        assigned = lambda cid: [
            (x["tier"], x["coverage"]["cap"])
            for x in self.current(cid=cid)["exitLadder"]["levels"]
        ]
        self.assertEqual(assigned(self.origin), [(1, "0.2"), (2, "0.1")])
        self.assertEqual(assigned(child), [(2, "0.2"), (3, "0.5")])
        self.f.stop()
        self.f.start()
        self.passive(
            size=".4", origin=child, holder=self.other, new=self.trader("later")
        )
        self.assertEqual(assigned(child), [(2, "0.2"), (3, "0.1")])
        rows = self.group(group)
        self.assertEqual(
            sum(D(p["coverage"]["cap"]) for p in rows if p["state"] == "armed"), 1
        )
        self.assertEqual(self.audit(1)["transfers"], 3)
        self.f.cmd(
            self.short, "cancel_position_exit", scope="ladder", id=group, want=422
        )
        self.assertEqual(
            self.f.cmd(self.long, "cancel_position_exit", scope="ladder", id=group)[
                "cancelled"
            ],
            5,
        )
        self.assertEqual(self.audit(1)["active"], 0)

    def test_same_nonce_and_stale_batch_cannot_replace_latest(self):
        body = self.draft()
        k = uuid.uuid4().hex
        with (
            second_service(self.f) as peer,
            ThreadPoolExecutor(max_workers=4) as workers,
        ):
            result = list(
                workers.map(
                    lambda i: self.post(body, key=k, server=self.f if i % 2 else peer),
                    range(6),
                )
            )
        self.assertTrue(all(x == result[0] for x in result))
        self.post(body, want=422)
        self.post({**body, "workingType": "contract"}, key=k, want=422)
        retrieved = self.f.api("/positions/exits/resolve", self.long, body, k)
        self.assertEqual(retrieved["item"], result[0])
        updated = self.draft(protect=True)
        late = uuid.uuid4().hex
        self.assertEqual(
            self.f.api("/positions/exits/resolve", self.long, updated, late)["status"],
            "abandoned",
        )
        self.post(updated, key=late, want=409)
        new = self.post(updated)
        self.assertEqual(new["replaced"], [x["id"] for x in result[0]["exitLevels"]])
        self.assertTrue(
            all(x["state"] == "replaced" for x in self.group(result[0]["id"]))
        )
        self.assertEqual(self.audit(2)["levels"], 6)

    def test_restrictions_bad_level_order_and_open_quantity_are_atomic(self):
        for items in [
            [],
            levels()[:1],
            levels() * 2,
            list(reversed(levels())),
            [levels()[0]] * 2,
            [levels()[0], dict(quantity=".2", stopLoss=leg(96))],
            [levels()[0], {**levels()[1], "quantity": "0.30005"}],
        ]:
            self.post(self.draft(levels=items), want=422)
        rules(self.f, self.admin, counts(8, 5), scope="futures", symbol="SOL")
        self.post(self.draft(), want=422)
        self.assertEqual(self.current()["exitLadder"]["levels"], [])
        rules(self.f, self.admin, counts(10, 10), scope="futures", symbol="SOL")
        fixed = self.protect()
        id = self.post(self.draft(protect=True))["id"]
        stale = self.draft()
        self.place(self.long, "sell", ".2", 110, intent="close", contract=self.origin)
        self.post(stale, want=422)
        self.post(self.draft(), want=422)
        data = self.draft(levels=levels()[:2])
        data["levels"][-1]["takeProfit"]["timeInForce"] = "IOC"
        self.post(data, want=422)
        self.assertTrue(all(x["state"] == "armed" for x in self.group(id)))
        self.assertEqual(self.current()["exitPlan"]["id"], fixed["id"])
        self.assertEqual(
            snapshot(self.f, self.long, "futures", "SOL")["used"], counts(8, 7)
        )
        self.audit(1)

    def test_short_and_reserved_quantity_on_gap(self):
        items = levels()
        for item in items:
            item["takeProfit"], item["stopLoss"] = item["stopLoss"], item["takeProfit"]
        r = self.post(
            self.draft(self.short, levels=items, followPosition=False), self.short
        )
        self.place(self.short, "buy", ".3", 90, intent="close", contract=self.origin)
        self.place(self.other, "sell", "1", 106)
        self.mark(108)
        current = self.group(r["id"], self.short)
        self.assertEqual([x["leg"] for x in current], ["stopLoss"] * 3)
        self.assertEqual([x["order"]["filled"] for x in current], ["0.2", "0.3", "0.2"])
        self.assertEqual(self.current(self.short)["selected"]["closeable"], "0")
        self.audit(1)

    def test_single_cancellation_and_limit_resting_settlement_support(self):
        items = levels()
        items[0]["takeProfit"] = leg(103, 102)
        g = self.post(self.draft(levels=items, followPosition=False))["id"]
        key = {"type": "exit_ladder", "id": g}
        self.f.cmd(self.other, "ticket", receipt=key, body="他人", want=422)
        ticket = self.f.cmd(self.long, "ticket", receipt=key, body="查询分档")["id"]
        self.f.cmd(self.support, "claim_ticket", id=ticket)
        self.assertIn(
            key,
            [
                x["key"]
                for x in self.f.api("/tickets/records?type=exit_ladder", self.long)[
                    "items"
                ]
            ],
        )
        self.place(self.other, "buy", ".1", 102)
        self.mark(103)
        self.f.cmd(self.long, "cancel_position_exit", id=self.group(g)[0]["id"])
        ack = self.f.cmd(self.long, "cancel_position_exit", id=g, scope="ladder")
        self.assertEqual(ack["cancelled"], 1)
        p = self.group(g)[2]
        self.assertEqual(
            (p["order"]["remaining"], p["order"]["state"]), ("0.1", "open")
        )
        msg = self.f.api("/tickets/" + ticket + "/messages", self.support)[
            "caseReceipt"
        ]
        self.assertEqual(msg["initial"]["state"], "armed")
        self.assertEqual(msg["current"]["state"], "ended")
        self.assertEqual(
            msg["current"]["activity"][0],
            {"tier": 1, "pending": 0, "resting": "0.1", "filled": "0.1"},
        )
        self.assertFalse(
            {"owner", "contract", "closeable", "margin", "balance"}
            & msg["current"].keys()
        )
        self.place(self.other, "buy", ".1", 102)
        self.assertEqual(self.group(g)[2]["order"]["filled"], "0.2")
        self.audit(1)
        self.f.cli("audit-support")

    def test_terms_tampering_detected_on_both_new_and_carried_lots(self):
        g = self.post(self.draft())["id"]
        self.passive(size=".8")
        self.audit(1)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE exit_plans SET high_trigger=high_trigger+1000000 WHERE ladder=? AND tier=3",
                (g,),
            )
        r = self.f.api("/staff/positions/exit-coverage/audit", self.admin)
        self.assertGreater(r["ladderDifferences"], 0)

    def test_five_levels_paginated_owner_only_and_frozen_descendants(self):
        rows = [dict(quantity=".2", takeProfit=leg(101 + i)) for i in range(5)]
        key = self.post(self.draft(levels=rows))["id"]
        self.passive(size=".7")
        whole = self.group(key)
        self.assertEqual(len(whole), 9)
        seen = []
        while len(seen) < len(whole):
            expected = {} if not seen else dict(before=seen[-1]["id"])
            page = self.group(key, limit=2, **expected)
            self.assertTrue(page)
            seen.extend(page)
        self.assertEqual(whole, seen)
        self.group(key, t=self.short, before=whole[0]["id"], want=422)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.me(self.long)["user"]["id"],
            field="frozen",
            value=True,
            reason="核对冻结分档保护",
        )
        self.assertFalse(any(x["state"] == "armed" for x in self.group(key)))
        self.assertEqual(self.audit(1)["active"], 0)

    def test_reprice_arms_on_contract_crossing_and_uses_opponent_bid(self):
        rows = [
            dict(
                quantity=".2",
                takeProfit=dict(
                    trigger="102",
                    execution="limit",
                    priceMatch="OPPONENT",
                    timeInForce="IOC",
                ),
            ),
            dict(quantity=".8", takeProfit=leg(105)),
        ]
        k = self.post(self.draft(levels=rows, workingType="contract", protect=True))[
            "id"
        ]
        self.place(self.other, "buy", ".2", 101)
        a, b = self.trader("maker"), self.trader("buyer")
        self.place(a, "sell", ".1", 102)
        self.place(b, "buy", ".1", 102)
        two, one = self.group(k)
        self.assertEqual(
            (one["observedPrice"], one["order"]["price"], one["order"]["filled"]),
            ("102", "101", "0.2"),
        )
        self.assertIsNotNone(one["observedSeq"])
        self.assertTrue(one["exitProtection"]["samples"][0]["qualified"])
        self.assertEqual(two["state"], "armed")
        self.audit(1)
