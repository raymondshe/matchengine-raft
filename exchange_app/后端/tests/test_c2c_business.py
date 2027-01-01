"""Shop hours, concurrent bookings and escrow through the public Rust API."""

import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from datetime import datetime, timezone
from threading import Barrier

from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_c2c_offers import authorize, take

RAILS = ("alipay", "wechat", "bank")
PATH = "/c2c/merchant/business"


class ShopHours(AdHelpers):
    def status(self, merchant, args=""):
        return self.f.api(PATH + args, merchant)

    def change(self, merchant, action, rev, **kwargs):
        return self.f.cmd(
            merchant, "c2c_business", action=action, expected=rev, **kwargs
        )

    def settled(self, merchant):
        self.wait_for(lambda: not self.status(merchant)["processing"])
        return self.status(merchant)

    def audit_shop(self, number):
        summary = self.audit()["summary"]
        self.assertEqual(
            (
                summary["businessEvents"],
                summary["businessDifferences"],
                summary["mismatches"],
            ),
            (number, 0, 0),
        )

    def test_break_queue_all_payment_channels_close_escrow_and_relist(self):
        m, uid = self.merchant("shop-hours")
        b, _, _ = self.user("hours-buyer")
        first = self.ad(m, "7", stock="50", rails=RAILS)
        second = self.ad(m, "7", stock="50", rails=RAILS)
        self.ad(m, "7", side="buy", stock="20", rails=RAILS)
        self.assertEqual(self.status(m)["revision"], "0")
        original = self.preview(b, rail="bank")
        selected = authorize(self.f, b, first, channel="alipay")
        held = self.wallet(m, field="held")
        pause = self.change(m, "break", "0")["businessEvent"]
        self.assertEqual(pause["dueMs"] - pause["atMs"], 3_600_000)
        self.assertEqual(self.status(m)["dueOffsetMinutes"], 480)
        self.assertEqual(self.status(m)["items"][0]["atOffsetMinutes"], 480)
        for rail in RAILS:
            self.assertIsNone(self.preview(b, rail=rail))
            hall = self.market("buy", rail, "&owner=" + uid)
            self.assertEqual(
                (hall["shop"]["business"]["mode"], hall["items"]), ("break", [])
            )
            self.assertIsNone(authorize(self.f, b, first, channel=rail, want=409))
            self.f.cmd(b, "p2p_order", ad=first, quantity="2", channel=rail, want=409)
        self.assertEqual(self.market("sell", "bank", "&owner=" + uid)["items"], [])
        self.edit(m, self.terms(m, first), price="8", want=409)
        self.assertEqual(self.wallet(m, field="held"), held)
        rev = self.change(m, "resume", pause["revision"])["id"]
        self.place(b, original, want=409)
        take(self.f, b, selected, want=409)
        self.assertEqual([a["id"] for a in self.market()["items"]], [first, second])
        orders = []
        another, _, _ = self.user("third-rail-buyer")
        for rail in RAILS:
            buyer = another if rail == "bank" else b
            q = authorize(self.f, buyer, first, channel=rail)
            order = take(self.f, buyer, q)["id"]
            self.assertEqual(
                self.read(buyer, order)["businessBooking"]["revision"], rev
            )
            self.f.cmd(
                buyer,
                "p2p_step",
                id=order,
                step="paid",
                payerReference="ISOLATED-" + rail,
            )
            orders.append(order)
        closed = self.change(m, "close", rev)["id"]
        end = self.settled(m)
        self.assertEqual(
            (end["mode"], end["inventoryUSDT"], end["onlineAds"]), ("closed", "0", 0)
        )
        self.assertEqual(
            (end["items"][0]["releasedUSDT"], end["items"][0]["pausedAds"]), ("94", 3)
        )
        self.assertEqual(
            (
                self.wallet(m, field="held"),
                self.wallet(m, "merchant_bond", field="held"),
            ),
            (6, 100),
        )
        for order in orders:
            self.f.release(m, order)
        self.assertEqual(
            (
                self.wallet(b),
                self.wallet(another),
                self.wallet(m, field="held"),
                self.wallet(m),
            ),
            (4, 2, 0, 894),
        )
        self.manage(m, self.terms(m, first), "resume", want=409)
        fields = dict(
            side="sell",
            price="8",
            quantity="10",
            minimum="1",
            maximum="5",
            methods=["bank"],
            payAccounts={"bank": "测试收款"},
        )
        self.f.cmd(m, "ad", **fields, want=409)
        draft = self.f.cmd(m, "ad", status="paused", **fields)["id"]
        self.assertEqual(self.terms(m, draft)["status"], "paused")
        self.change(m, "open", closed)
        self.assertEqual(self.market()["items"], [])
        live = self.manage(m, self.terms(m, first), "resume")
        self.assertEqual([a["id"] for a in self.market()["items"]], [live["id"]])
        self.assertEqual(self.wallet(m, field="held"), 44)
        self.audit_shop(4)

    def test_dual_writer_idempotency_admin_privacy_and_frozen_account(self):
        m, uid = self.merchant("hours-dual")
        b, _, _ = self.user("hours-peer")
        nonce = uuid.uuid4().hex
        body = {"kind": "c2c_business", "action": "break", "expected": "0"}
        self.f.api(PATH, self.support, want=422)
        for other in (self.support, b):
            self.f.api(PATH + "?owner=" + uid, other, want=403)
        self.change(b, "break", "0", want=422)
        gate = Barrier(10)
        with second_service(self.f) as peer, ThreadPoolExecutor(10) as pool:

            def call(i):
                gate.wait()
                return (self.f if i % 2 else peer).api("/command", m, body, nonce)

            results = list(pool.map(call, range(10)))
        self.assertTrue(all(r == results[0] for r in results))
        self.assertEqual(
            self.f.api(PATH + "/receipt", m, body, nonce)["item"], results[0]
        )
        self.assertIsNone(self.f.api(PATH + "/receipt", b, body, nonce)["item"])
        self.f.api(PATH + "/receipt", m, {**body, "action": "close"}, nonce, want=422)
        self.change(m, "resume", "0", want=409)
        rev = results[0]["id"]
        self.change(m, "resume", rev)
        p = self.status(self.admin, "?owner=" + uid + "&limit=1")
        prior = self.status(
            self.admin, "?owner=" + uid + "&limit=1&before=" + p["next"]
        )
        self.assertEqual(
            ([x["action"] for x in p["items"]], [x["action"] for x in prior["items"]]),
            (["resume"], ["break"]),
        )
        self.f.cmd(
            self.admin,
            "user_control",
            target=uid,
            field="frozen",
            value=True,
            reason="隔离库存复核",
        )
        self.change(m, "break", p["revision"], want=403)
        self.assertIsNone(self.market(more="&owner=" + uid)["shop"])
        self.audit_shop(2)

    def test_verified_device_switch_invalidates_old_store_operations(self):
        m, uid, creds = self.user("hours-device")
        self.credit(m, 150)
        self.f.cmd(m, "merchant_apply")
        self.f.cmd(
            self.admin,
            "merchant_review",
            target=uid,
            decision="approved",
            required="100",
            reason="验证设备交接",
        )
        self.f.cmd(m, "merchant_pledge", quantity="100")
        nonce = uuid.uuid4().hex
        body = dict(kind="c2c_business", action="break", expected="0")
        original = self.f.api("/command", m, body, nonce)
        key = uuid.uuid4().hex + uuid.uuid4().hex
        proof = self.f.email_proof("device", creds, key)
        active = self.f.api("/login", data={**creds, **proof}, device=key)["token"]
        self.f.api(PATH, m, want=401)
        self.f.api(PATH + "/receipt", m, body, nonce, want=401)
        self.change(m, "resume", original["id"], want=401)
        self.f.api(PATH, active, want=401)
        self.assertEqual(
            self.f.api(PATH + "/receipt", active, body, nonce, device=key)["item"],
            original,
        )
        ack = self.f.api(
            "/command",
            active,
            dict(kind="c2c_business", action="resume", expected=original["id"]),
            uuid.uuid4().hex,
            device=key,
        )
        self.assertEqual(ack["businessEvent"]["mode"], "open")
        self.audit_shop(2)

    def test_invalid_schedules_manual_reopening_and_owner_version(self):
        m, uid = self.merchant("hours-schedule")
        day = datetime.now(timezone.utc).weekday()
        invalid = (
            [None] * 7,
            [[0, 0]] * 7,
            [[1380, 240], [180, 600]] + [None] * 5,
            [[0, 1441]] * 7,
        )
        for days in invalid:
            self.change(
                m, "schedule", "0", schedule={"zone": "UTC", "days": days}, want=422
            )
        self.change(
            m,
            "schedule",
            "0",
            schedule={"zone": "bad/Shanghai", "days": [[0, 1440]] * 7},
            want=422,
        )
        terms = {
            "zone": "UTC",
            "days": [None if i == day else [0, 1440] for i in range(7)],
        }
        rev = self.change(m, "schedule", "0", schedule=terms)["id"]
        self.assertEqual(self.status(m)["mode"], "closed")
        self.change(m, "open", rev, want=422)
        terms["days"] = [[0, 1440]] * 7
        rev = self.change(m, "schedule", rev, schedule=terms)["id"]
        self.assertEqual(self.status(m)["mode"], "closed")
        rev = self.change(m, "open", rev)["id"]
        self.ad(m, "7")
        shop = self.market(more="&owner=" + uid)["shop"]["business"]
        self.assertEqual((shop["schedule"], shop["mode"]), (terms, "open"))
        self.assertGreater(shop["dueMs"], time.time() * 1000)
        self.assertEqual(shop["dueOffsetMinutes"], 0)
        self.change(m, "schedule", rev, schedule=terms, want=422)
        self.change(m, "schedule", rev, schedule=None)
        self.assertIsNone(self.status(m)["dueMs"])
        self.audit_shop(4)

    def test_wall_clock_cutoff_and_early_break_end_survive_restart(self):
        m, uid = self.merchant("clock-merch")
        n, nid = self.merchant("break-merch")
        b, _, _ = self.user("clock-buyer")
        ad = self.ad(m, "7")
        self.ad(n, "8")
        # Choose a real UTC minute boundary, far enough ahead to commit both schedules.
        now = datetime.now(timezone.utc)
        end_ms = (int(now.timestamp()) // 60 + 1) * 60000
        if end_ms - time.time() * 1000 < 3000:
            end_ms += 60000
        date = datetime.fromtimestamp(end_ms / 1000 - 0.001, timezone.utc)
        days = [None] * 7
        days[date.weekday()] = [0, date.hour * 60 + date.minute + 1]
        if date.date() != now.date():
            # A minute just beyond midnight belongs to the current overnight window.
            days[date.weekday()] = None
            days[now.weekday()] = [
                now.hour * 60 + now.minute,
                date.hour * 60 + date.minute + 1,
            ]
        terms = {"zone": "UTC", "days": days}
        self.change(m, "schedule", "0", schedule=terms)
        rev = self.change(n, "schedule", "0", schedule=terms)["id"]
        paused = self.change(n, "break", rev)["businessEvent"]
        self.assertEqual(paused["dueMs"], end_ms)
        q = authorize(self.f, b, ad)
        self.f.stop()
        try:
            time.sleep(max(0, (end_ms / 1000 + 0.05) - time.time()))
        finally:
            self.f.start()
        for shop, owner, action in ((m, uid, "hours_end"), (n, nid, "break_end")):
            self.assertEqual(self.market(more="&owner=" + owner)["items"], [])
            status = self.settled(shop)
            event = status["items"][0]
            self.assertEqual(
                (event["action"], event["atMs"], event["releasedUSDT"]),
                (action, end_ms, "50"),
            )
            self.assertGreaterEqual(event["recordedMs"], end_ms)
            self.assertEqual(
                (self.wallet(shop), self.wallet(shop, field="held")), (900, 0)
            )
        take(self.f, b, q, want=409)
        self.audit_shop(5)

    def test_resting_cancellation_and_administrative_freeze_while_closing(self):
        seller, uid = self.merchant("two-inventory-queues")
        buyer, _, _ = self.user("paid-during-break")
        ad = self.ad(seller, "7", stock="40", rails=RAILS)
        self.ad(seller, "7", stock="40", rails=RAILS)

        other, _, _ = self.user("cancelled-during-break")

        def reserve(q, party):
            return self.f.cmd(party, "p2p_order", ad=ad, quantity=q, channel="alipay")[
                "id"
            ]

        paid, cancelled, pending = (
            reserve("5", buyer),
            reserve("4", other),
            reserve("3", buyer),
        )
        self.f.cmd(buyer, "p2p_step", id=paid, step="paid", payerReference="LOCAL-PAID")
        rev = self.change(seller, "break", "0")["id"]
        self.f.cmd(other, "p2p_step", id=cancelled, step="cancel")
        self.assertEqual(self.terms(seller, ad)["quantity"], "32")
        self.assertEqual(self.wallet(seller, field="held"), 80)
        self.assertFalse(self.market(more="&owner=" + uid)["items"])
        with closing(sqlite3.connect(self.f.db, timeout=10)) as db:
            # Hold the voluntary queue until the real administrator cleanup has settled.
            db.execute(
                "CREATE TRIGGER fixture_later_close AFTER INSERT ON c2c_shop_jobs BEGIN UPDATE c2c_shop_jobs SET turn_ms=turn_ms+600000 WHERE owner=NEW.owner; END"
            )
            db.commit()
            self.change(seller, "close", rev)
            self.f.cmd(
                self.admin,
                "user_control",
                target=uid,
                field="frozen",
                value=True,
                reason="冻结与打烊同时处理",
            )
            self.wait_for(lambda: self.wallet(seller, field="held") == 8)
            self.assertIsNone(self.market(more="&owner=" + uid)["shop"])
            db.execute("DROP TRIGGER fixture_later_close")
            db.execute("UPDATE c2c_shop_jobs SET turn_ms=0 WHERE owner=?", (uid,))
            db.commit()
        event = self.settled(seller)["items"][0]
        self.assertEqual((event["pausedAds"], event["releasedUSDT"]), (0, "0"))
        self.assertEqual(self.terms(seller, ad)["status"], "closed")
        self.f.cmd(
            self.admin,
            "user_control",
            target=uid,
            field="frozen",
            value=False,
            reason="核对两笔原订单",
        )
        # An account freeze moves both orders to independent custody review.
        self.f.api(
            "/c2c/releases/challenge",
            seller,
            {"order": paid},
            uuid.uuid4().hex,
            want=422,
        )
        for order, disposition in (
            (paid, "resolve_release"),
            (pending, "resolve_refund"),
        ):
            receipt = self.read(buyer, order)
            self.assertEqual(receipt["state"], "disputed")
            case = receipt["review"]
            self.f.cmd(
                self.admin,
                "p2p_step",
                id=order,
                review=case,
                step=disposition,
                reason="单人不可结算",
                want=422,
            )
            room = self.f.cmd(
                self.support, "c2c_review_room", review=case, party="buyer"
            )["ticket"]
            self.f.cmd(buyer, "message", id=room, body="请核对本单的付款状态")
            self.assertIn(
                "请核对本单的付款状态",
                str(
                    self.f.api("/tickets/" + room + "/messages", self.support)[
                        "messages"
                    ]
                ),
            )
            proposal = self.f.cmd(
                self.support,
                "bond_propose",
                order=order,
                review=case,
                quantity="0",
                disposition=disposition,
                reason="按原单付款状态结算",
            )["id"]
            self.f.cmd(
                self.admin,
                "bond_review",
                id=proposal,
                decision="approved",
                reason="独立核对托管余额",
            )
        self.assertEqual(
            (self.read(buyer, paid)["state"], self.read(buyer, pending)["state"]),
            ("filled", "refunded"),
        )
        self.assertEqual(
            (
                self.wallet(seller),
                self.wallet(seller, field="held"),
                self.wallet(buyer),
            ),
            (895, 0, 5),
        )
        self.assertEqual(self.wallet(seller, "merchant_bond", field="held"), 100)
        self.audit_shop(2)

    def test_rollback_of_one_inventory_batch_does_not_delay_other_merchants(self):
        a, aid = self.merchant("retry-hours")
        b, bid = self.merchant("good-hours")
        self.ad(a, "7")
        self.ad(b, "8")
        # A reversible write failure in one disposable shop tests isolation of independent queues.
        with closing(sqlite3.connect(self.f.db, timeout=10)) as db:
            db.execute(
                "CREATE TRIGGER fixture_pause_failure BEFORE INSERT ON c2c_shop_pauses WHEN (SELECT owner FROM c2c_shop_events WHERE seq=NEW.event)='"
                + aid
                + "' BEGIN SELECT raise(ABORT,'fixture inventory offline'); END"
            )
            db.commit()
            rev = self.change(a, "close", "0")["id"]
            self.change(b, "close", "0")
            self.assertEqual(self.settled(b)["items"][0]["releasedUSDT"], "50")
            self.assertEqual(
                (self.wallet(a, field="held"), self.status(a)["processing"]), (50, True)
            )
            self.change(a, "open", rev, want=409)
            db.execute("DROP TRIGGER fixture_pause_failure")
            db.commit()
        self.f.stop()
        self.f.start()
        self.assertEqual(self.settled(a)["items"][0]["releasedUSDT"], "50")
        self.assertEqual(
            self.status(self.admin, "?owner=" + bid)["items"][0]["pausedAds"], 1
        )
        self.audit_shop(2)
