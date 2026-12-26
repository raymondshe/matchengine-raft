"""Privately funded SOL close orders, projected book depth and immutable per-side wallet receipts."""

import sqlite3
import subprocess
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode

from fixture import BIN
from test_c2c_express import ExpressCase


class PerpCloses(ExpressCase):
    sandbox = True

    def setUp(self):
        super().setUp()
        self.credentials = {}
        self.long, self.lid = self.funded("close-long")
        self.short, self.sid = self.funded("close-short")
        self.book, self.bid = self.funded("close-book")
        self.post(self.long, "buy", "2", 100)
        self.post(self.short, "sell", "2", 100)
        self.lot = self.risk(self.long)["selected"]["id"]

    def funded(self, name):
        token, uid, credentials = self.user(name)
        self.credentials[uid] = credentials
        self.f.cmd(token, "sandbox_fund")
        self.move(token, "futures", 800)
        return token, uid

    def post(self, token, side, size, price, **options):
        return self.order(
            token, side, size, price, venue="perp", sym="SOL", leverage=10, **options
        )

    def close(self, token, side, size, price, **options):
        return self.post(
            token, side, size, price, intent="close", contract=self.lot, **options
        )

    def quote(self, token, quantity, price, want=200, **terms):
        return self.f.api(
            "/positions/close-quote",
            token,
            dict(contract=self.lot, quantity=str(quantity), price=str(price), **terms),
            want=want,
        )

    def receipt(self, token, oid, **params):
        return self.f.api(
            "/orders/receipt?" + urlencode(dict(order=oid, **params)), token
        )

    def history(self, token, want=200, **params):
        return self.f.api(
            "/positions/settlements?" + urlencode(params), token, want=want
        )

    def risk(self, token, **params):
        return self.f.api(
            "/positions/risk?" + urlencode(dict(symbol="SOLUSDT", **params)), token
        )

    def sql(self, query, args=()):
        with closing(sqlite3.connect(self.f.db, timeout=12)) as db, db:
            return db.execute(query, args).fetchall()

    def audit_close(self):
        result = self.f.api("/positions/settlements/audit", self.admin)
        self.assertEqual(result["mismatches"], 0, result)
        self.f.cli("audit-perp-closes")
        return result["receipts"]

    def test_depth_partials_exact_execution_journals_pages_and_restart(self):
        self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )
        self.post(self.book, "buy", ".4", 102)
        self.post(self.book, "buy", ".3", 101)
        balances = self.wallet(self.long, "futures")
        count = self.sql("SELECT count(*) FROM movements")
        self.quote(self.long, "1", 98, type="limit", timeInForce="GTD", want=422)
        self.quote(
            self.long,
            "1",
            98,
            type="limit",
            timeInForce="GTD",
            goodTillDate=(int(time.time()) + 4) * 1000,
            want=422,
        )
        gtd = self.quote(
            self.long,
            "1",
            98,
            timeInForce="GTD",
            goodTillDate=(int(time.time()) + 700) * 1000,
        )
        self.assertEqual(gtd["depth"]["outcome"], "rest_remainder")
        for policy, expected in [
            ("GTC", "rest_remainder"),
            ("IOC", "cancel_remainder"),
            ("FOK", "fok_expired"),
            ("GTX", "maker_rejected"),
        ]:
            q = self.quote(self.long, "1", 98, type="limit", timeInForce=policy)[
                "depth"
            ]
            self.assertEqual(q["outcome"], expected)
            self.assertEqual(q["quantity"], "0.7" if policy in ("GTC", "IOC") else "0")
        self.assertEqual(self.sql("SELECT count(*) FROM movements"), count)
        preview = self.quote(self.long, 1, 98, type="market")["depth"]
        self.assertEqual(
            preview["levels"],
            [{"price": "102", "quantity": "0.4"}, {"price": "101", "quantity": "0.3"}],
        )
        self.assertEqual(
            [
                preview[k]
                for k in (
                    "unfilled",
                    "averagePrice",
                    "quoteAmount",
                    "margin",
                    "realizedPnl",
                    "feeDue",
                    "netAtQuotedFee",
                )
            ],
            ["0.3", "101.57142857", "71.1", "7", "1.1", "0.0711", "8.0289"],
        )
        self.assertEqual(
            self.close(self.long, "sell", 1, 98, timeInForce="FOK")["state"], "expired"
        )
        self.assertEqual(self.audit_close(), 0)
        key = uuid.uuid4().hex

        def submit(_):
            return self.close(self.long, "sell", 1, 98, kind="market", nonce=key)

        with ThreadPoolExecutor(4) as pool:
            orders = list(pool.map(submit, range(4)))
        self.assertEqual(orders, [orders[0]] * 4)
        oid = orders[0]["id"]
        self.assertEqual(orders[0]["state"], "cancelled")
        result = self.receipt(self.long, oid)
        summary = result["detail"]["closeSettlement"]
        self.assertEqual(
            [
                summary[k]
                for k in (
                    "count",
                    "quantity",
                    "unlinked",
                    "complete",
                    "fee",
                    "walletChange",
                )
            ],
            ["2", "0.7", "0", True, "0.0711", "8.0289"],
        )
        self.assertEqual(
            self.wallet(self.long, "futures") - balances,
            Decimal(summary["walletChange"]),
        )
        self.assertEqual(
            self.risk(self.long, selected=self.lot)["selected"]["closeable"], "1.3"
        )
        history = self.history(self.long, contract=self.lot, limit=1)
        chunk = (
            history["items"]
            + self.history(
                self.long, contract=self.lot, before=history["next"], limit=1
            )["items"]
        )
        self.assertEqual(chunk, [i["settlement"] for i in result["items"]])
        for row in chunk:
            self.assertEqual(
                self.receipt(self.long, oid, fill=row["fill"])["items"][0][
                    "settlement"
                ],
                row,
            )
            self.assertNotIn("owner", row)
            self.assertEqual(
                self.sql(
                    "SELECT uid,free_delta,held_delta FROM movements WHERE seq=?",
                    (row["pnlMovement"],),
                ),
                [(self.lid, 0, int(Decimal(row["realizedPnl"]) * 10**8))],
            )
            returned = int(
                (Decimal(row["margin"]) + Decimal(row["realizedPnl"])) * 10**8
            )
            self.assertEqual(
                self.sql(
                    "SELECT uid,free_delta,held_delta FROM movements WHERE seq=?",
                    (row["returnMovement"],),
                ),
                [(self.lid, returned, -returned)],
            )
        self.assertEqual(self.history(self.short, order=oid)["items"], [])
        self.history(self.long, scope="platform", want=403)
        self.history(self.support, scope="platform", want=403)
        self.history("", want=401)
        for t in [self.long, self.support]:
            self.f.api("/positions/settlements/audit", t, want=403)
        self.quote(self.book, 1, 100, want=422)
        self.assertEqual(
            {
                r["owner"]
                for r in self.history(self.admin, scope="platform", symbol="SOL")[
                    "items"
                ]
            },
            {self.lid},
        )
        self.assertEqual(self.audit_close(), 2)
        self.f.stop()
        self.f.start()
        self.assertEqual(submit(0), orders[0])
        self.assertEqual(self.receipt(self.long, oid)["items"], result["items"])

    def test_same_lot_both_close_immutable_links_and_private_support_snapshot(self):
        first = self.close(self.short, "buy", 1, 102)["id"]
        self.close(self.long, "sell", ".4", 101)
        ticket = self.f.cmd(
            self.short,
            "ticket",
            receipt={"type": "order", "id": first},
            body="请核对这个平空委托的盈亏",
        )["id"]
        self.close(self.long, "sell", ".6", 102)
        r = self.receipt(self.short, first)
        self.assertEqual(r["detail"]["closeSettlement"]["realizedPnl"], "-2")
        self.assertEqual(r["detail"]["closeSettlement"]["walletChange"], "8")
        card = self.f.api("/tickets/" + ticket + "/messages", self.short)["caseReceipt"]
        self.assertEqual(
            [card[k]["closeSettlement"]["quantity"] for k in ["initial", "current"]],
            ["0.4", "1"],
        )
        self.f.api("/tickets/" + ticket + "/messages", self.long, want=422)
        all_rows = self.history(self.admin, scope="platform")["items"]
        for item in r["items"]:
            rows = [i for i in all_rows if i["fill"] == item["seq"]]
            self.assertEqual({i["role"] for i in rows}, {"maker", "taker"})
            self.assertEqual(
                {i["settledContract"] for i in rows},
                {item["settlement"]["settledContract"]},
            )
            self.assertEqual(sum(Decimal(i["realizedPnl"]) for i in rows), 0)
            self.assertNotEqual(rows[0]["returnMovement"], rows[1]["returnMovement"])
        self.assertEqual(self.audit_close(), 4)
        self.f.cli("audit-support")
        self.sql(
            "UPDATE support_cases SET snapshot=json_set(snapshot,'$.closeSettlement.walletChange','999') WHERE ticket=?",
            (ticket,),
        )
        mismatched = subprocess.run(
            [str(BIN), "audit-support"], env=self.f.env, capture_output=True
        )
        self.assertNotEqual(mismatched.returncode, 0)
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("UPDATE perp_close_receipts SET journal=journal")
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("DELETE FROM perp_close_receipts")
        self.sql("DROP TRIGGER perp_close_keep")
        self.sql(
            "DELETE FROM perp_close_receipts WHERE seq=(SELECT min(seq) FROM perp_close_receipts)"
        )
        mismatch = self.f.api("/positions/settlements/audit", self.admin)
        self.assertEqual([r["check"] for r in mismatch["issues"]], ["receipt_missing"])
        missing = mismatch["issues"][0]
        token = self.long if missing["order"] != first else self.short
        self.f.api(
            "/orders/receipt?order=" + missing["order"] + "&fill=" + missing["fill"],
            token,
            want=422,
        )

    def test_self_prevention_partial_and_atomic_failed_settlement(self):
        self.post(self.book, "buy", ".4", 102)
        own = self.post(self.long, "buy", ".6", 101)["id"]
        self.post(self.book, "buy", ".6", 100)
        for mode, size in [
            ("EXPIRE_BOTH", "0.4"),
            ("EXPIRE_TAKER", "0.4"),
            ("EXPIRE_MAKER", "1"),
        ]:
            q = self.quote(self.long, 1, 99, selfTradePreventionMode=mode)["depth"]
            self.assertEqual(q["quantity"], size)
            self.assertEqual(
                q["outcome"], "filled" if size == "1" else "self_prevented"
            )
        self.sql(
            "CREATE TRIGGER qa_stop_close BEFORE INSERT ON perp_close_receipts BEGIN SELECT RAISE(ABORT,'test settlement rollback'); END"
        )
        key = uuid.uuid4().hex
        before = (
            self.sql("SELECT COUNT(*) FROM fills"),
            self.wallet(self.long, "futures"),
            self.sql("SELECT COUNT(*) FROM movements"),
        )
        self.close(
            self.long,
            "sell",
            1,
            99,
            nonce=key,
            selfTradePreventionMode="EXPIRE_BOTH",
            want=500,
        )
        self.assertEqual(
            before,
            (
                self.sql("SELECT COUNT(*) FROM fills"),
                self.wallet(self.long, "futures"),
                self.sql("SELECT COUNT(*) FROM movements"),
            ),
        )
        self.assertEqual(self.receipt(self.long, own)["detail"]["state"], "open")
        self.sql("DROP TRIGGER qa_stop_close")
        r = self.close(
            self.long, "sell", 1, 99, nonce=key, selfTradePreventionMode="EXPIRE_BOTH"
        )
        self.assertEqual(r["state"], "expired_in_match")
        d = self.receipt(self.long, r["id"])["detail"]
        self.assertEqual(
            (d["closeSettlement"]["quantity"], d["preventedQuantity"]), ("0.4", "0.6")
        )
        self.assertEqual(self.audit_close(), 1)

    def test_gtd_deadline_changes_capacity_and_risk_tag_while_writer_is_held(self):
        oid = self.close(
            self.long,
            "sell",
            "1.3",
            109,
            timeInForce="GTD",
            goodTillDate=(int(time.time()) + 900) * 1000,
        )["id"]
        bid = self.post(
            self.book,
            "buy",
            "1",
            102,
            timeInForce="GTD",
            goodTillDate=(int(time.time()) + 900) * 1000,
        )["id"]
        end = (int(time.time()) + 3) * 1000
        with closing(sqlite3.connect(self.f.db, timeout=8)) as db:
            db.execute(
                "UPDATE order_deadlines SET good_till_ms=? WHERE order_id IN (?,?)",
                (end, oid, bid),
            )
            db.commit()
            db.execute("BEGIN IMMEDIATE")
            initial = self.risk(self.long, selected=self.lot)
            self.assertEqual(initial["selected"]["closeable"], "0.7")
            self.assertEqual(
                self.quote(self.long, ".7", 100)["depth"]["quantity"], "0.7"
            )
            time.sleep(max(0, end / 1000 - time.time() + 0.04))
            past = self.risk(self.long, selected=self.lot, known=initial["tag"])
            self.assertNotEqual(past["tag"], initial["tag"])
            self.assertEqual(
                (past["selected"]["pendingClose"], past["selected"]["closeable"]),
                ("0", "2"),
            )
            self.assertEqual(
                next(i for i in self.me(self.long)["contracts"] if i["id"] == self.lot)[
                    "closeable"
                ],
                "2",
            )
            self.assertEqual(
                self.f.api("/positions/history?selected=" + self.lot, self.long)[
                    "selected"
                ]["closeable"],
                "2",
            )
            q = self.quote(self.long, "2", 100, type="market")
            self.assertEqual(
                (q["closeable"], q["depth"]["outcome"]), ("2", "no_liquidity")
            )
            self.assertEqual(
                db.execute("SELECT state FROM orders WHERE id=?", (oid,)).fetchone(),
                ("open",),
            )
            db.rollback()
        self.wait_for(
            lambda: self.receipt(self.long, oid)["detail"]["state"] == "expired"
        )
        self.assertEqual(self.audit_close(), 0)

    def test_partial_close_then_oco_and_batch_child_settlements(self):
        plan = self.f.cmd(
            self.long,
            "position_exit",
            contract=self.lot,
            symbol="SOL",
            workingType="mark",
            sizeMode="all",
            takeProfit={
                "trigger": "103",
                "execution": "limit",
                "price": "101",
                "timeInForce": "IOC",
            },
            stopLoss={"trigger": "95", "execution": "market"},
        )["id"]
        self.post(self.book, "buy", ".2", 100)
        self.close(self.long, "sell", ".2", 100, kind="market")
        self.post(self.book, "buy", ".5", 102)
        self.f.prices["SOL"] = 103

        def read_plan():
            return self.f.api("/positions/exits", self.long)["items"][0]

        self.wait_for(lambda: read_plan()["state"] == "triggered", 40)
        child = read_plan()["order"]["id"]
        rows = self.f.api("/positions/exits/fills?plan=" + plan, self.long)["items"]
        self.assertEqual(rows, self.receipt(self.long, child)["items"])
        self.assertEqual(rows[0]["settlement"]["realizedPnl"], "1")
        self.post(self.book, "buy", ".3", 103)
        quote = self.f.api("/positions/close-all/quote", self.long)
        batch = self.f.cmd(
            self.long, "position_close_all", authorization=quote["authorization"]
        )["id"]

        def report():
            return self.f.api("/positions/close-all/" + batch, self.long)

        self.wait_for(lambda: report()["batch"]["state"] == "done")
        child = report()["items"][0]["order"]
        self.assertEqual(
            self.receipt(self.long, child)["items"][0]["settlement"]["realizedPnl"],
            "0.9",
        )
        self.assertEqual(self.audit_close(), 3)

    def test_cross_closes_with_carried_legs_and_repeated_maker_price(self):
        opposite, _ = self.funded("other-long")
        self.post(opposite, "buy", "1", 99)
        self.post(self.book, "sell", "1", 99)
        other = self.risk(self.book)["selected"]["id"]
        first = self.post(self.book, "buy", ".3", 102, intent="close", contract=other)[
            "id"
        ]
        second = self.post(self.book, "buy", ".3", 102, intent="close", contract=other)[
            "id"
        ]
        preview = self.quote(self.long, 1, 98, type="market")["depth"]
        self.assertEqual(preview["levels"], [{"price": "102", "quantity": "0.6"}])
        close = self.close(self.long, "sell", "1", 98, kind="market")["id"]
        for oid in (first, second):
            r = self.receipt(self.book, oid)["items"][0]["settlement"]
            self.assertEqual(
                (r["contract"], r["side"], r["realizedPnl"], r["margin"]),
                (other, "short", "-0.9", "2.97"),
            )
            same = next(
                i["settlement"]
                for i in self.receipt(self.long, close)["items"]
                if i["seq"] == r["fill"]
            )
            self.assertNotEqual(same["settledContract"], r["settledContract"])
            self.assertEqual(same["realizedPnl"], "0.6")
        self.assertEqual(self.history(opposite)["items"], [])
        self.assertEqual(self.history(self.short)["items"], [])
        self.assertEqual(self.audit_close(), 4)

    def test_bound_device_freeze_and_wallet_receipt_access(self):
        self.post(self.book, "buy", ".2", 101)
        out = self.close(self.long, "sell", ".2", 100)
        receipt = "/orders/receipt?order=" + out["id"]
        key = uuid.uuid4().hex + uuid.uuid4().hex
        credentials = self.credentials[self.lid]
        self.assertEqual(
            self.f.api("/login", data=credentials, device=key),
            {"step": "verify_device"},
        )
        proof = self.f.email_proof("device", credentials, key)
        new = self.f.api("/login", data={**credentials, **proof}, device=key)["token"]
        terms = dict(contract=self.lot, quantity="0.1", price="100", type="market")
        for token, device in [
            (self.long, key),
            (self.long, self.f.device),
            (new, self.f.device),
        ]:
            self.f.api("/positions/settlements", token, device=device, want=401)
            self.f.api(receipt, token, device=device, want=401)
            self.f.api("/positions/close-quote", token, terms, device=device, want=401)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.lid,
            field="frozen",
            value=True,
            reason="逐笔结算权限测试",
        )
        quote = self.f.api("/positions/close-quote", new, terms, device=key)
        self.assertFalse(quote["priceBand"]["allowed"])
        self.assertIsNone(quote["depth"])
        order = dict(
            kind="order",
            venue="perp",
            symbol="SOL",
            side="sell",
            intent="close",
            **terms,
        )
        self.f.api("/command", new, order, uuid.uuid4().hex, device=key, want=403)
        self.assertEqual(
            self.f.api(receipt, new, device=key)["detail"]["closeSettlement"][
                "quantity"
            ],
            "0.2",
        )
        self.assertEqual(
            self.f.api("/positions/settlements", new, device=key)["items"][0]["order"],
            out["id"],
        )
        self.assertEqual(self.audit_close(), 1)

    def test_display_caps_price_levels_but_matches_every_level(self):
        for tick in range(21):
            price = Decimal("102") - Decimal(tick) / 100
            self.post(self.book, "buy", ".06", str(price))
        quote = self.quote(self.long, "1.26", 101, timeInForce="FOK")["depth"]
        self.assertEqual(
            (quote["outcome"], quote["levelCount"], len(quote["levels"])),
            ("filled", 21, 20),
        )
        self.assertEqual(
            (quote["quantity"], quote["averagePrice"], quote["realizedPnl"]),
            ("1.26", "101.9", "2.394"),
        )
        order = self.close(self.long, "sell", "1.26", 101, timeInForce="FOK")["id"]
        first = self.receipt(self.long, order, limit=10)
        second = self.receipt(self.long, order, limit=10, before=first["next"])
        third = self.receipt(self.long, order, limit=10, before=second["next"])
        fills = first["items"] + second["items"] + third["items"]
        self.assertEqual(len({x["settlement"]["seq"] for x in fills}), 21)
        self.assertEqual(third["next"], None)
        self.assertEqual(first["detail"]["closeSettlement"]["averagePrice"], "101.9")
        self.assertEqual(self.audit_close(), 21)
