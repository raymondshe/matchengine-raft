"""Buyer/seller inbox, committed state changes, private read receipts and migration."""

from contextlib import closing
from concurrent.futures import ThreadPoolExecutor
import json
import sqlite3
import uuid

from test_account_stream import PrivateSocket, SNAPSHOT
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service

FEED = SNAPSHOT + "&c2cStream=1"


class PartyActivity(AdHelpers):
    def setUp(self):
        super().setUp()
        self.seller, self.sid = self.merchant("activity-shop")
        self.buyer, self.bid, self.creds = self.user("activity-buyer")
        self.adid = self.ad(self.seller, "7", rails=("alipay", "wechat", "bank"))

    def open_order(self, channel="bank", quantity="2"):
        return self.f.cmd(
            self.buyer, "p2p_order", ad=self.adid, channel=channel, quantity=quantity
        )["id"]

    def feed(self, token):
        return self.f.api(FEED, token)["accountStream"]

    def page(self, token, suffix=""):
        return self.f.api("/c2c/inbox" + suffix, token)

    def msg(self, token, oid, body, server=None):
        return (server or self.f).cmd(token, "p2p_message", order=oid, body=body)["seq"]

    def seen(self, token, oid, seq, want=200, server=None):
        return (server or self.f).api(
            "/c2c/inbox/" + oid + "/read", token, dict(through=seq), want=want
        )

    def test_funded_ad_has_live_order_and_payment_without_wallet_changes_and_release_on_all_rails(
        self,
    ):
        old = self.f.api(SNAPSHOT, self.seller)["accountStream"]
        self.assertNotIn("c2c", old["cursor"])
        self.assertNotIn("c2cActivity", old)
        with (
            closing(PrivateSocket(self.f)) as seller,
            closing(PrivateSocket(self.f)) as buyer,
        ):
            for socket, token in [(seller, self.seller), (buyer, self.buyer)]:
                baseline = self.feed(token)
                self.assertEqual(
                    socket.subscribe(socket.proof(self.f, token), baseline["cursor"])[
                        "event"
                    ],
                    "ready",
                )
            for rail in ("bank", "alipay", "wechat"):
                oid = self.open_order(rail)
                created = seller.next("update")
                bc = buyer.next("update")
                self.assertNotIn("wallets", created)
                self.assertNotIn("positionSummary", created)
                for event in (created, bc):
                    self.assertEqual(event["c2cActivity"]["changed"][0]["id"], oid)
                    self.assertNotIn("private-payout", json.dumps(event))
                self.assertEqual(self.page(self.seller)["items"][0]["role"], "seller")
                self.f.cmd(self.buyer, "p2p_step", id=oid, step="paid")
                paid = seller.next("update")
                buyer.next("update")
                self.assertTrue(paid["c2cActivity"]["releaseAttention"])
                self.assertNotIn("wallets", paid)
                self.f.release(self.seller, oid)
                for socket, t in [(seller, self.seller), (buyer, self.buyer)]:
                    final = socket.next("update")
                    self.assertEqual(final["wallets"], self.me(t)["wallets"])
                    self.assertEqual(final["cursor"], self.feed(t)["cursor"])
                    self.assertFalse(final["c2cActivity"]["releaseAttention"])
                self.assertEqual(self.page(self.buyer)["items"][0]["state"], "filled")
        report = self.audit()["summary"]
        self.assertEqual(
            (
                report["activityDifferences"],
                report["mismatches"],
                self.wallet(self.buyer),
            ),
            (0, 0, 6),
        )

    def test_many_offline_orders_resume_bounded_and_page_every_conversation(self):
        self.adid = self.ad(self.seller, "7", stock="65")
        baseline = self.feed(self.buyer)["cursor"]
        ids = []
        for i in range(65):
            order = self.open_order(quantity="1")
            if i % 8 == 0:
                self.msg(self.seller, order, f"第 {i} 单")
            self.f.cmd(self.buyer, "p2p_step", id=order, step="paid")
            self.f.release(self.seller, order)
            ids.append(order)
        with closing(PrivateSocket(self.f)) as socket:
            summary = socket.subscribe(socket.proof(self.f, self.buyer), baseline)
        self.assertEqual(summary["event"], "update")
        self.assertIsNone(summary["c2cActivity"]["changed"])
        self.assertEqual(summary["c2cActivity"]["unreadChats"], 9)
        first = self.page(self.buyer, "?limit=50")
        last = self.page(self.buyer, "?limit=50&before=" + first["next"])
        self.assertEqual([o["id"] for o in first["items"] + last["items"]], ids[::-1])
        self.assertIsNone(last["next"])
        self.assertEqual(self.wallet(self.buyer), 65)
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_chat_privacy_two_nodes_ack_race_restart_and_no_duplicate_writer(self):
        a = self.open_order()
        b = self.open_order("wechat")
        with second_service(self.f) as peer, closing(PrivateSocket(self.f)) as live:
            start = self.feed(self.buyer)["cursor"]
            self.assertEqual(
                live.subscribe(live.proof(peer, self.buyer), start)["event"], "ready"
            )
            first = self.msg(self.seller, a, "第一条，核对本单", peer)
            update = live.next("update")
            self.assertEqual(update["c2cActivity"]["unreadChats"], 1)
            self.assertNotIn("核对本单", json.dumps(update, ensure_ascii=False))
            own = self.msg(self.buyer, a, "买方回复")
            later = self.msg(self.seller, a, "第二条")
            other = self.msg(self.seller, b, "另一笔订单")
            before = self.page(self.buyer, "?scope=unread")
            self.assertEqual([r["id"] for r in before["items"]], [b, a])
            with ThreadPoolExecutor(3) as pool:
                jobs = [
                    pool.submit(self.seen, self.buyer, a, first, 200, s)
                    for s in (peer, self.f, peer)
                ]
                self.assertTrue(all(j.result()["unread"] for j in jobs))
            self.seen(self.buyer, a, own, 422)
            self.seen(self.buyer, a, other, 422)
            self.seen(self.admin, a, later, 404)
            self.assertEqual(self.page(self.admin)["items"], [])
            self.assertFalse(self.seen(self.buyer, a, later)["unread"])
            after = self.page(self.buyer)
            self.assertEqual([r["id"] for r in after["items"]], [b, a])
            self.assertEqual(after["summary"]["unreadChats"], 1)
            with closing(sqlite3.connect(self.f.db)) as guard:
                guard.execute("BEGIN IMMEDIATE")
                self.assertFalse(self.seen(self.buyer, a, first, server=peer)["unread"])
                self.seen(self.admin, a, later, 404, server=peer)
                guard.rollback()
            self.assertEqual(self.page(self.buyer)["summary"], after["summary"])
        self.f.stop()
        self.f.start()
        self.assertEqual(self.page(self.buyer, "?scope=unread")["items"][0]["id"], b)
        self.seen(self.buyer, b, other)
        self.assertEqual(
            self.page(self.buyer, "?scope=unread")["summary"]["unreadChats"], 0
        )
        self.assertEqual(
            self.page(self.seller, "?scope=unread")["items"][0]["lastMessage"][
                "preview"
            ],
            "第二条",
        )
        self.assertEqual(self.audit()["summary"]["activityDifferences"], 0)

    def test_cancel_window_earlier_than_payment_and_server_snapshot_versions(self):
        oid = self.open_order()
        s = self.feed(self.seller)["cursor"]
        self.f.cmd(
            self.buyer,
            "p2p_step",
            step="cancel",
            id=oid,
            cancelReason="seller_requested",
            expectedOutcome="waiting",
            unpaid=True,
        )
        receipt = self.read(self.buyer, oid)
        row = self.f.api("/c2c/orders", self.buyer)
        self.assertGreater(receipt["cancel_due"], receipt["serverTime"])
        self.assertLess(receipt["cancel_due"], receipt["deadline"] * 1000)
        self.assertEqual(row["items"][0]["cancel_due"], receipt["cancel_due"])
        self.assertEqual(row["activityRevision"], receipt["activityRevision"])
        with closing(PrivateSocket(self.f)) as resumed:
            event = resumed.subscribe(resumed.proof(self.f, self.seller), s)
        self.assertTrue(event["c2cActivity"]["cancellation"]["waitingForMe"])
        self.f.cmd(
            self.seller,
            "p2p_step",
            step="cancel_accept",
            id=oid,
            request=row["items"][0]["cancel_id"],
            unpaid=True,
        )
        done = self.read(self.buyer, oid)
        self.assertEqual(
            (done["state"], done["payinfo"], done["cancel_due"]),
            ("cancelled", "", None),
        )
        self.assertGreater(
            int(done["activityRevision"]), int(receipt["activityRevision"])
        )
        self.assertEqual(self.page(self.buyer)["items"][0]["state"], "cancelled")

    def test_existing_orders_backfill_last_message_and_start_with_no_fabricated_unreads(
        self,
    ):
        a = self.open_order()
        b = self.open_order("wechat")
        self.msg(self.buyer, a, "first")
        latest = self.msg(self.seller, a, "retained reply")
        self.assertEqual(self.page(self.buyer)["summary"]["unreadChats"], 1)
        old = self.f.api("/c2c/messages?order=" + a, self.buyer)["items"]
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db, db:
            for (r,) in db.execute(
                "SELECT name FROM sqlite_schema WHERE type='trigger' AND name LIKE 'c2c_activity_%'"
            ).fetchall():
                db.execute("DROP TRIGGER " + r)
            db.executescript(
                "DROP VIEW c2c_activity_input; DROP TABLE c2c_party_activity; DROP TABLE c2c_activity_heads;"
            )
        self.f.start()
        page = self.page(self.buyer)
        self.assertEqual(page["summary"]["unreadChats"], 0)
        self.assertEqual({r["id"] for r in page["items"]}, {a, b})
        retained = next(o for o in page["items"] if o["id"] == a)
        self.assertEqual(retained["lastMessage"]["seq"], latest)
        self.assertEqual(
            self.f.api("/c2c/messages?order=" + a, self.buyer)["items"], old
        )
        self.assertEqual(self.audit()["summary"]["activityDifferences"], 0)
        self.msg(self.seller, a, "after upgrade")
        self.assertEqual(self.page(self.buyer, "?scope=unread")["items"][0]["id"], a)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE c2c_activity_heads SET unread=17 WHERE uid=?", (self.bid,)
            )
        self.assertGreater(self.audit()["summary"]["activityDifferences"], 0)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE c2c_activity_heads SET unread=1 WHERE uid=?", (self.bid,)
            )

    def test_order_notice_isolate_reconnect_new_device_and_unread_pagination(self):
        outside, _, _ = self.user("other-activity")
        ids = [self.open_order(rail) for rail in ("bank", "alipay")]
        for o in ids:
            self.msg(self.seller, o, "private " + o)
        p = self.page(self.buyer, "?scope=unread&limit=1")
        self.assertEqual([r["id"] for r in p["items"]], [ids[1]])
        self.assertEqual(
            [
                r["id"]
                for r in self.page(
                    self.buyer, "?scope=unread&limit=1&before=" + p["next"]
                )["items"]
            ],
            [ids[0]],
        )
        self.assertEqual(self.page(outside)["items"], [])
        self.assertEqual(
            self.feed(outside)["c2cActivity"], dict(revision="0", unreadChats=0,takerSlots={"limit":2,"used":0,"remaining":2})
        )
        old = self.feed(self.buyer)["cursor"]
        with closing(PrivateSocket(self.f)) as live:
            self.assertEqual(
                live.subscribe(live.proof(self.f, self.buyer), old)["event"], "ready"
            )
            device = uuid.uuid4().hex * 2
            proof = self.f.email_proof("device", self.creds, device)
            new = self.f.api("/login", data={**self.creds, **proof}, device=device)[
                "token"
            ]
            self.assertEqual(live.next()["code"], 401)
            self.f.api("/c2c/inbox", self.buyer, want=401)
            self.assertEqual(
                self.f.api("/c2c/inbox?scope=unread", new, device=device)["summary"][
                    "unreadChats"
                ],
                2,
            )
