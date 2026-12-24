"""Real concurrent admissions across raw, selected and express C2C entry points."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
import sqlite3
import uuid

from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_c2c_offers import authorize, booking, take


def slots(f, token):
    return f.api("/p2p/me?c2c=paged", token)["takerSlots"]


class TakerSlots(AdHelpers):
    def test_shared_last_slot_and_retry_receipt_on_two_writers(self):
        shop, mid = self.merchant("slot-shop")
        buyer, uid, _ = self.user("slot-buyer")
        ad = self.ad(shop, "7", stock="30", rails=("alipay", "wechat", "bank"))
        first = self.f.cmd(buyer, "p2p_order", ad=ad, quantity="2", channel="bank")[
            "id"
        ]
        self.assertEqual(slots(self.f, buyer), {"used": 1, "limit": 2, "remaining": 1})
        selected = authorize(self.f, buyer, ad, channel="wechat")
        express = self.preview(buyer, "2", rail="alipay")
        bodies = [
            dict(kind="p2p_order", ad=ad, quantity="2", channel="bank"),
            booking(selected),
            dict(
                kind="p2p_order",
                ad=ad,
                quantity="2",
                channel="alipay",
                expectedPrice="7",
                expressQuote=express["proof"],
            ),
        ]
        gate = Barrier(15)
        with second_service(self.f) as peer, ThreadPoolExecutor(15) as pool:

            def submit(i):
                body = bodies[i % 3]
                nonce = uuid.uuid4().hex
                gate.wait()
                return (
                    body,
                    nonce,
                    (self.f if i % 2 else peer).api(
                        "/command", buyer, body, nonce, want=(200, 409, 422)
                    ),
                )

            results = list(pool.map(submit, range(15)))
            winners = [(body, key, r) for body, key, r in results if "id" in r]
            self.assertEqual(len(winners), 1)
            body, key, r = winners[0]
            self.assertEqual(peer.api("/command", buyer, body, key), r)
            second = r["id"]
            self.assertEqual(
                self.read(buyer, second)["takerAdmission"],
                dict(limit=2, usedBefore=1, usedAfter=2),
            )
            self.assertNotIn("takerAdmission", self.read(shop, second))
            self.assertEqual(slots(peer, shop)["used"], 0)
            self.assertEqual(slots(peer, buyer)["remaining"], 0)
            self.assertIsNone(authorize(peer, buyer, ad, want=422))
            self.assertIsNone(self.preview(buyer, "1", want=422))
            page = peer.api("/c2c/orders?state=taker_open&limit=1", buyer)
            other = peer.api(
                "/c2c/orders?state=taker_open&limit=1&before=" + page["next"], buyer
            )
            self.assertEqual(
                [page["items"][0]["id"], other["items"][0]["id"]], [second, first]
            )
            self.assertEqual(
                peer.api("/c2c/orders?state=taker_open", shop)["items"], []
            )
            peer.cmd(
                buyer, "p2p_step", id=first, step="paid", payerReference="PRIVATE-TEST"
            )
            self.assertEqual(slots(self.f, buyer)["used"], 2)
            peer.release(shop, first)
            self.assertEqual(slots(self.f, buyer)["used"], 1)
            third = take(peer, buyer, authorize(peer, buyer, ad, channel="wechat"))[
                "id"
            ]
            self.assertEqual(slots(peer, buyer)["used"], 2)
            for oid in (second, third):
                peer.cmd(buyer, "p2p_step", id=oid, step="cancel")
        self.assertEqual((slots(self.f, buyer)["used"], self.wallet(buyer)), (0, 2))
        summary = self.audit()["summary"]
        self.assertEqual(
            (
                summary["takerAdmissions"],
                summary["takerSlotDifferences"],
                summary["mismatches"],
            ),
            (3, 0, 0),
        )

    def test_seller_taking_a_buy_ad_and_buyer_share_slots_until_escrow_is_settled(self):
        shop, mid = self.merchant("slot-bid")
        buyer, uid, _ = self.user("slot-taker")
        self.credit(buyer, 12)
        ask = self.ad(shop, "7", rails=("bank", "alipay"))
        bid = self.ad(shop, "7", side="buy", rails=("wechat",))
        bought = self.f.cmd(buyer, "p2p_order", ad=ask, quantity="2", channel="alipay")[
            "id"
        ]
        sold = self.f.cmd(
            buyer,
            "p2p_order",
            ad=bid,
            quantity="3",
            channel="wechat",
            payment="仅隔离测试",
        )["id"]
        self.f.cmd(shop, "p2p_step", id=sold, step="paid", payerReference="LOCAL-TEST")
        case = self.f.cmd(
            buyer, "p2p_step", id=sold, step="dispute", reason="核实收款"
        )["review"]
        self.assertEqual(slots(self.f, buyer)["used"], 2)
        self.assertEqual(slots(self.f, shop)["used"], 0)
        self.f.cmd(buyer, "p2p_order", ad=ask, quantity="1", channel="bank", want=422)
        self.assertEqual(self.wallet(buyer, field="held"), 3)
        self.f.cmd(
            self.admin,
            "p2p_step",
            id=sold,
            review=case,
            step="resolve_refund",
            reason="隔离订单双方核对退款",
        )
        self.assertEqual(slots(self.f, buyer)["remaining"], 1)
        self.f.cmd(buyer, "p2p_step", id=bought, step="cancel")
        self.assertEqual(
            (
                slots(self.f, buyer)["used"],
                self.wallet(buyer),
                self.wallet(buyer, field="held"),
            ),
            (0, 12, 0),
        )
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_independent_reconciliation_of_booked_count_and_private_receipt(self):
        seller, _ = self.merchant("audit-slot")
        user, _, _ = self.user("audit-slot-customer")
        stranger, _, _ = self.user("unrelated-customer")
        ad = self.ad(seller, "7")
        ids = [
            self.f.cmd(user, "p2p_order", ad=ad, quantity="2", channel="bank")["id"]
            for _ in range(2)
        ]
        self.read(stranger, ids[0], want=404)
        for oid in ids:
            self.f.cmd(user, "p2p_step", id=oid, step="cancel")
        # Model a damaged historical receipt on this disposable offline ledger.
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute("DROP TRIGGER c2c_taker_admission_fixed")
            db.execute(
                "UPDATE c2c_taker_admissions SET occupied_before=0 WHERE order_id=?",
                (ids[1],),
            )
            db.commit()
        report = self.audit()
        self.assertEqual(report["summary"]["takerSlotDifferences"], 1)
        self.assertTrue(
            any(
                "taker_slot_booking" in row["checks"] and row["order"] == ids[1]
                for row in report["items"]
            )
        )
