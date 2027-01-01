"""Authenticated WebSockets in front of the real two-party order book."""

from contextlib import ExitStack, closing
import json
import os
import sqlite3
import struct
import uuid

from test_chart_stream import ChartSocket
from test_c2c_incoming import second_service
from test_platform import PlatformCase

SNAPSHOT = "/me?positions=paged&c2c=paged&inbox=paged&tradingStream=1"
ZERO = dict(orders="0", movements="0", fills="0")


class PrivateSocket(ChartSocket):
    def __init__(self, server):
        super().__init__(server.base, path="/api/account/stream")
        self.challenge = self.next("challenge")["challenge"]

    def proof(self, server, token, device=None):
        return server.api(
            "/account/stream/authorize",
            token,
            dict(challenge=self.challenge),
            device=device,
        )

    def subscribe(self, proof, cursor):
        data = json.dumps(dict(**proof, cursor=cursor)).encode()
        key = os.urandom(4)
        length = (
            bytes([128 | len(data)])
            if len(data) < 126
            else bytes([128 | 126]) + struct.pack("!H", len(data))
        )
        self.conn.sendall(
            bytes([129])
            + length
            + key
            + bytes(b ^ key[i % 4] for i, b in enumerate(data))
        )
        return self.next()


class AccountStream(PlatformCase):
    def snapshot(self, t):
        return self.f.api(SNAPSHOT, t)

    def test_two_party_partial_execution_offline_fill_cancel_and_exact_wallets(self):
        a, aid, _ = self.user("feed-maker")
        b, bid, _ = self.user("feed-buyer")
        stranger, _, _ = self.user("feed-other")
        self.credit(a, 1, native=True)
        self.move(a, "spot", 1, "ETH")
        self.credit(b, 1000)
        self.move(b, "spot", 1000)
        ca = self.snapshot(a)["accountStream"]["cursor"]
        cb = self.snapshot(b)["accountStream"]["cursor"]
        with (
            closing(PrivateSocket(self.f)) as maker,
            closing(PrivateSocket(self.f)) as buyer,
        ):
            self.assertEqual(
                maker.subscribe(maker.proof(self.f, a), ca)["event"], "ready"
            )
            self.assertEqual(
                buyer.subscribe(buyer.proof(self.f, b), cb)["event"], "ready"
            )
            order = self.order(a, "sell", ".1", 2000)["id"]
            opened = maker.next("update")
            self.assertEqual((opened["from"], opened["orders"][0]["id"]), (ca, order))
            self.assertEqual(opened["orderReports"][0]["remaining"], "0.1")
            taken = self.order(b, "buy", ".02", 2000)
            ma, bu = maker.next("update"), buyer.next("update")
            self.assertEqual((ma["owner"], bu["owner"]), (aid, bid))
            self.assertEqual((ma["from"], bu["from"]), (opened["cursor"], cb))
            self.assertEqual(ma["orders"][0]["remaining"], "0.08")
            self.assertEqual(ma["executions"][0]["order"], order)
            self.assertEqual(bu["executions"][0]["order"], taken["id"])
            self.assertEqual(ma["executions"][0]["role"], "maker")
            self.assertEqual(bu["executions"][0]["role"], "taker")
            self.assertEqual(ma["executions"][0]["seq"], bu["executions"][0]["seq"])
            self.assertNotIn(taken["id"], json.dumps(ma))
            self.assertNotIn(bid, json.dumps(ma))
            self.assertEqual(ma["wallets"], self.snapshot(a)["wallets"])
            self.assertEqual(bu["wallets"], self.snapshot(b)["wallets"])
        self.order(b, "buy", ".03", 2000)
        self.f.cmd(a, "cancel_order", id=order)
        self.f.stop()
        self.f.start()
        with closing(PrivateSocket(self.f)) as resumed:
            final = resumed.subscribe(resumed.proof(self.f, a), ma["cursor"])
        private = self.snapshot(a)
        self.assertEqual(final["cursor"], private["accountStream"]["cursor"])
        self.assertEqual(final["orderReports"][0]["state"], "cancelled")
        self.assertEqual(
            [r["remaining"] for r in reversed(final["orderReports"])], ["0.05", "0.05"]
        )
        self.assertEqual(final["wallets"], private["wallets"])
        self.assertEqual(
            final["orders"][0], next(o for o in private["orders"] if o["id"] == order)
        )
        f = final["executions"][0]
        receipt = self.f.api("/orders/receipt?order=" + order + "&fill=" + f["seq"], a)
        self.assertEqual(f["atMs"], receipt["items"][0]["atMs"])
        self.assertEqual(private["accountStream"]["executions"][0], f)
        self.assertEqual(
            self.snapshot(stranger)["accountStream"],
            dict(
                owner=self.me(stranger)["user"]["id"],
                cursor=ZERO,
                executions=[],
                latestOrder=None,
            ),
        )

    def test_authorization_on_either_replica_and_switching_devices_closes_old_socket(
        self,
    ):
        t, uid, credentials = self.user("bound-stream")
        alt = uuid.uuid4().hex + uuid.uuid4().hex
        with second_service(self.f) as peer, closing(PrivateSocket(peer)) as ws:
            self.f.api(
                "/account/stream/authorize",
                t,
                dict(challenge=ws.challenge),
                device=alt,
                want=401,
            )
            self.f.api(
                "/account/stream/authorize", data=dict(challenge=ws.challenge), want=401
            )
            original = ws.proof(self.f, t)
            self.assertEqual(ws.subscribe(original, ZERO)["event"], "ready")
            with closing(PrivateSocket(self.f)) as separate:
                self.assertEqual(separate.subscribe(original, ZERO)["code"], 401)
            self.credit(t, 5)
            self.assertEqual(ws.next("update")["wallets"], self.snapshot(t)["wallets"])
            proof = self.f.email_proof("device", credentials, alt)
            second = self.f.api("/login", data={**credentials, **proof}, device=alt)[
                "token"
            ]
            closed = ws.next()
            self.assertEqual((closed["event"], closed["code"]), ("unavailable", 401))
            self.assertNotIn("owner", closed)
            with closing(PrivateSocket(peer)) as valid:
                baseline = self.f.api(SNAPSHOT, second, device=alt)["accountStream"]
                self.assertEqual(
                    valid.subscribe(
                        valid.proof(self.f, second, alt), baseline["cursor"]
                    )["event"],
                    "ready",
                )
                self.f.api("/logout", second, {}, device=alt)
                self.assertEqual(valid.next()["code"], 401)

    def test_revoked_between_authorization_and_handshake_and_wrong_owner_proof(self):
        t, uid, _ = self.user("expired-stream")
        other, other_id, _ = self.user("different-owner")
        with closing(PrivateSocket(self.f)) as a:
            p = a.proof(self.f, other)
            self.assertEqual(a.subscribe({**p, "owner": uid}, ZERO)["code"], 401)
        with closing(PrivateSocket(self.f)) as socket:
            approval = socket.proof(self.f, t)
            self.f.api("/logout", t, {})
            self.assertEqual(socket.subscribe(approval, ZERO)["code"], 401)
        with closing(PrivateSocket(self.f)) as active:
            self.assertEqual(
                active.subscribe(active.proof(self.f, other), ZERO)["event"], "ready"
            )
            self.f.cmd(
                self.admin,
                "user_control",
                target=other_id,
                field="banned",
                value=True,
                reason="账户保护核验",
            )
            self.assertEqual(active.next()["code"], 401)

    def test_subscription_bounds_incremental_gap_and_exact_history(self):
        a, uid, _ = self.user("window-stream")
        self.credit(a, 1, native=True)
        self.move(a, "spot", 1, "ETH")
        baseline = self.snapshot(a)["accountStream"]["cursor"]
        with ExitStack() as stack:
            for _ in range(4):
                ws = stack.enter_context(closing(PrivateSocket(self.f)))
                self.assertEqual(
                    ws.subscribe(ws.proof(self.f, a), baseline)["event"], "ready"
                )
            with closing(PrivateSocket(self.f)) as extra:
                self.assertEqual(
                    extra.subscribe(extra.proof(self.f, a), baseline)["code"], 429
                )
        for _ in range(130):
            order = self.order(a, "sell", ".01", 2450)
            self.f.cmd(a, "cancel_order", id=order["id"])
        final = self.snapshot(a)
        self.assertEqual(len(final["orders"]), 130)
        self.assertEqual(final["accountStream"]["latestOrder"]["state"], "cancelled")
        with closing(PrivateSocket(self.f)) as old:
            reset = old.subscribe(old.proof(self.f, a), baseline)
            self.assertEqual(
                reset,
                dict(event="reset", owner=uid, cursor=final["accountStream"]["cursor"]),
            )
        with closing(PrivateSocket(self.f)) as live:
            self.assertEqual(
                live.subscribe(live.proof(self.f, a), reset["cursor"])["event"], "ready"
            )
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(
                db.execute(
                    "SELECT COUNT(*) FROM account_order_events WHERE uid=?", (uid,)
                ).fetchone(),
                (256,),
            )
        before = self.snapshot(a)["accountStream"]
        self.order(a, "sell", "2", 2450, want=422)
        self.assertEqual(self.snapshot(a)["accountStream"], before)
        with closing(PrivateSocket(self.f)) as forward:
            res = forward.subscribe(
                forward.proof(self.f, a),
                {**reset["cursor"], "fills": "9223372036854775807"},
            )
            self.assertEqual(res["event"], "reset")

    def test_conditional_close_reports_children_without_exposing_other_orders(self):
        from test_position_exits import leg

        longs, shorts, bidder, seller = [
            self.user("private-perp-" + n)[0] for n in ["long", "short", "bid", "offer"]
        ]
        for token in (longs, shorts, bidder, seller):
            self.credit(token, 500)
            self.move(token, "futures", 500)
        terms = dict(venue="perp", sym="SOL", leverage=5)
        self.order(longs, "buy", "0.6", 100, **terms)
        self.order(shorts, "sell", "0.6", 100, **terms)
        lot = self.f.api("/positions/risk?symbol=SOLUSDT", longs)["selected"]["id"]
        self.f.cmd(
            longs,
            "position_exit",
            symbol="SOL",
            contract=lot,
            takeProfit=leg(105),
            stopLoss=leg(95),
            workingType="contract",
            sizeMode="all",
        )
        before = self.snapshot(longs)
        with closing(PrivateSocket(self.f)) as stream:
            self.assertEqual(
                stream.subscribe(
                    stream.proof(self.f, longs), before["accountStream"]["cursor"]
                )["event"],
                "ready",
            )
            self.order(seller, "sell", ".4", 105, **terms)
            receipt = self.order(bidder, "buy", "1", 105, **terms)
            self.assertEqual(receipt["filled"], "1")
            event = stream.next("update")
        final = self.snapshot(longs)
        self.assertEqual(final["positionSummary"], event["positionSummary"])
        self.assertEqual(
            (before["positionSummary"]["open"], event["positionSummary"]["open"]),
            (1, 0),
        )
        self.assertEqual(event["wallets"], final["wallets"])
        (q,) = event["executions"]
        self.assertEqual(
            (q["side"], q["quantity"], q["price"], q["wallet"]),
            ("sell", "0.6", "105", "futures"),
        )
        self.assertNotIn(receipt["id"], json.dumps(event))
        details = self.f.api(
            "/orders/receipt?order=" + q["order"] + "&fill=" + q["seq"], longs
        )
        self.assertEqual(details["items"][0]["settlement"]["realizedPnl"], "3")
        self.assertEqual(final["accountStream"]["executions"][0], q)

    def test_c2c_bond_and_releases_on_three_rails_update_only_the_owners_pockets(self):
        shop, merchant, _ = self.user("stream-merchant")
        customer, buyer, _ = self.user("stream-c2c")
        self.credit(shop, 250)
        self.f.cmd(shop, "merchant_apply")
        self.f.cmd(
            self.admin,
            "merchant_review",
            target=merchant,
            decision="approved",
            required="100",
            reason="担保核验",
        )
        before = self.snapshot(shop)["accountStream"]["cursor"]
        with (
            closing(PrivateSocket(self.f)) as seller,
            closing(PrivateSocket(self.f)) as client,
        ):
            self.assertEqual(
                seller.subscribe(seller.proof(self.f, shop), before)["event"], "ready"
            )
            self.assertEqual(
                client.subscribe(client.proof(self.f, customer), ZERO)["event"], "ready"
            )
            self.f.cmd(shop, "merchant_pledge", quantity="100")
            bond = seller.next("update")
            self.assertEqual(bond["wallets"], self.snapshot(shop)["wallets"])
            self.assertEqual(self.wallet(shop), 150)
            rails = ("bank", "wechat", "alipay")
            ad = self.f.cmd(
                shop,
                "ad",
                side="sell",
                price="7.1",
                quantity="30",
                minimum="1",
                maximum="10",
                methods=list(rails),
                payAccounts={r: "private-payout-" + r for r in rails},
            )["id"]
            escrow = seller.next("update")
            self.assertEqual(escrow["wallets"], self.snapshot(shop)["wallets"])
            self.assertEqual(self.wallet(shop, field="held"), 30)
            cursor = ZERO
            for i, rail in enumerate(rails, 1):
                order = self.f.cmd(
                    customer, "p2p_order", ad=ad, quantity="2", channel=rail
                )["id"]
                self.f.cmd(customer, "p2p_step", id=order, step="paid")
                self.f.release(shop, order)
                paid = client.next("update")
                self.assertEqual((paid["owner"], paid["from"]), (buyer, cursor))
                self.assertEqual(paid["wallets"], self.snapshot(customer)["wallets"])
                self.assertEqual(self.wallet(customer), 2 * i)
                self.assertFalse(
                    any(
                        word in json.dumps(paid)
                        for word in ("private-payout", merchant, "payAccounts")
                    )
                )
                self.assertNotIn("executions", paid)
                cursor = paid["cursor"]
            self.assertEqual(self.wallet(shop, field="held"), 24)
        self.assertEqual(
            self.f.api("/c2c/reconciliation", self.admin)["summary"]["mismatches"], 0
        )

    def test_larger_execution_gap_uses_snapshot_and_retains_all_fill_receipts(self):
        maker, _, _ = self.user("offline-many")
        buyer, _, _ = self.user("take-many")
        self.credit(maker, 2, native=True)
        self.move(maker, "spot", 2, "ETH")
        self.credit(buyer, 3000)
        self.move(buyer, "spot", 3000)
        order = self.order(maker, "sell", "1.29", 2000)["id"]
        start = self.snapshot(maker)["accountStream"]["cursor"]
        for _ in range(129):
            self.order(buyer, "buy", ".01", 2000)
        with closing(PrivateSocket(self.f)) as ws:
            msg = ws.subscribe(ws.proof(self.f, maker), start)
        final = self.snapshot(maker)["accountStream"]
        self.assertEqual(msg["event"], "reset")
        self.assertEqual(msg["cursor"], final["cursor"])
        self.assertEqual(len(final["executions"]), 24)
        self.assertTrue(all(r["order"] == order for r in final["executions"]))
        all_rows = []
        cursor = ""
        while True:
            page = self.f.api(
                "/orders/receipt?order="
                + order
                + "&limit=37"
                + ("&before=" + cursor if cursor else ""),
                maker,
            )
            all_rows.extend(page["items"])
            cursor = page["next"]
            if not cursor:
                break
        self.assertEqual(len({r["seq"] for r in all_rows}), 129)
        self.assertEqual(
            [r["seq"] for r in all_rows[:24]], [r["seq"] for r in final["executions"]]
        )

    def test_historical_owner_correction_invalidates_previous_projection(self):
        a, old, _ = self.user("history-owner")
        b, new, _ = self.user("correct-owner")
        self.credit(a, 1, native=True)
        self.move(a, "spot", 1, "ETH")
        oid = self.order(a, "sell", ".01", 2400)["id"]
        self.f.cmd(a, "cancel_order", id=oid)
        with (
            closing(PrivateSocket(self.f)) as previous,
            closing(PrivateSocket(self.f)) as recipient,
        ):
            baseline = self.snapshot(a)["accountStream"]["cursor"]
            self.assertEqual(
                previous.subscribe(previous.proof(self.f, a), baseline)["event"],
                "ready",
            )
            self.assertEqual(
                recipient.subscribe(recipient.proof(self.f, b), ZERO)["event"], "ready"
            )
            with closing(sqlite3.connect(self.f.db)) as db, db:
                db.execute("UPDATE orders SET uid=? WHERE id=?", (new, oid))
            private = previous.next()
            self.assertEqual(private["event"], "reset")
            self.assertNotIn(new, json.dumps(private))
            mine = self.snapshot(a)
            self.assertFalse(any(r["id"] == oid for r in mine["orders"]))
            self.assertIsNone(mine["accountStream"]["latestOrder"])
            delta = recipient.next("update")
            self.assertEqual([r["id"] for r in delta["orders"]], [oid])
            self.assertTrue(all(r["uid"] == new for r in delta["orders"]))
            with closing(sqlite3.connect(self.f.db)) as db, db:
                db.execute("UPDATE orders SET uid=? WHERE id=?", (old, oid))
