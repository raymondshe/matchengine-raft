"""Chosen advertisements through real device-authenticated HTTP and two database writers."""

import base64
import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier
from urllib.parse import urlencode

from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_c2c_payees import change, ref, save


def authorize(
    f,
    token,
    ad,
    *,
    unit="USDT",
    amount="2",
    side="buy",
    channel="bank",
    price="7",
    want=200,
    **more,
):
    fields = dict(
        ad=ad,
        unit=unit,
        amount=amount,
        side=side,
        channel=channel,
        expectedPrice=price,
        minBond="100",
    )
    return f.api("/c2c/market/quote", token, {**fields, **more}, want=want).get("quote")


def public(q):
    return {k: v for k, v in q.items() if k not in ("proof", "nick")}


def booking(q, **extra):
    return {
        **dict(
            kind="c2c_take_offer",
            ad=q["ad"],
            quoteId=q["id"],
            offerQuote=q["proof"],
            channel=q["channel"],
            expectedPrice=q["price"],
            quantity=q["quantity"],
            approved=public(q),
        ),
        **extra,
    }


def take(f, token, q, *, nonce=None, want=200, **extra):
    return f.api(
        "/command", token, booking(q, **extra), nonce or uuid.uuid4().hex, want=want
    )


class SelectedOffers(AdHelpers):
    def check_audit(self, total):
        s = self.audit()["summary"]
        self.assertEqual(
            (s["selectedOfferOrders"], s["selectedOfferDifferences"], s["mismatches"]),
            (total, 0, 0),
        )

    def test_shop_hall_and_all_rails_use_the_same_cash_boundaries(self):
        m, mid = self.merchant("selected-precision")
        b, _, _ = self.user("selected-buyer")
        self.credit(b, 3)
        channels = ("bank", "wechat", "alipay")
        full = self.ad(
            m, "7", stock=".999999", low=".99", high=".999999", rails=channels
        )
        impossible = self.ad(
            m, "12000", stock=".0001", low=".000001", high=".0001", rails=channels
        )
        preferred = self.ad(
            m, "15000", stock=".0001", low=".000001", high=".0001", rails=channels
        )
        sell = self.ad(
            m,
            "7",
            side="buy",
            stock=".999999",
            low=".99",
            high=".999999",
            rails=channels,
        )

        def ids(amount, side, **filters):
            query = urlencode(dict(side=side, amount=amount, unit="CNY", **filters))
            return [r["id"] for r in self.f.api("/c2c/market?" + query)["items"]]

        for rail in channels:
            for filters in (
                {},
                dict(channel=rail),
                dict(owner=mid),
                dict(owner=mid, channel=rail),
            ):
                self.assertIn(full, ids("7", "buy", **filters))
                self.assertIn(sell, ids("7", "sell", **filters))
                self.assertEqual(ids(".03", "buy", **filters), [preferred])
            self.assertEqual(
                authorize(self.f, b, full, unit="CNY", amount="7", channel=rail)[
                    "quantity"
                ],
                "0.999999",
            )
            self.assertEqual(
                authorize(
                    self.f,
                    b,
                    sell,
                    side="sell",
                    unit="CNY",
                    amount="7",
                    channel=rail,
                    payment="private",
                )["quantity"],
                "0.999999",
            )
        authorize(
            self.f, b, impossible, unit="CNY", amount=".03", price="12000", want=422
        )
        self.assertEqual(
            authorize(self.f, b, preferred, unit="CNY", amount=".03", price="15000")[
                "quantity"
            ],
            "0.000002",
        )
        # 0.015 rounds into the 0.02 cash order, while 0.025 belongs to 0.03.
        lower = self.ad(m, "5000", stock=".000003", low=".000003", high=".000003")
        upper = self.ad(m, "5000", stock=".000005", low=".000005", high=".000005")
        self.assertIn(lower, ids(".02", "buy", channel="bank"))
        self.assertNotIn(upper, ids(".02", "buy", channel="bank"))
        self.assertEqual(
            authorize(self.f, b, lower, unit="CNY", amount=".02", price="5000")["fiat"],
            "0.02",
        )
        authorize(self.f, b, upper, unit="CNY", amount=".02", price="5000", want=422)
        maximum = self.ad(m, "999999999.99", stock="1", low="1", high="1")
        q = authorize(
            self.f, b, maximum, unit="CNY", amount="999999999.99", price="999999999.99"
        )
        self.assertEqual(self.read(b, take(self.f, b, q)["id"])["fiat"], "999999999.99")
        self.check_audit(1)

    def test_accepts_only_specified_ad_party_terms_routing_and_whole_amount(self):
        m, mid = self.merchant("selected-seller")
        other, _ = self.merchant("cheaper-ad")
        b, bid, _ = self.user("selected-customer")
        third, _, _ = self.user("other-customer")
        self.ad(other, "6")
        ad = self.ad(m, "7", rails=("bank", "alipay", "wechat"))
        for who, status in [("", 401), (self.support, 422), (m, 422)]:
            authorize(self.f, who, ad, want=status)
        for fields in [
            dict(channel=""),
            dict(channel="unknown"),
            dict(amount=".0000001"),
            dict(unit="CNY", amount=".001"),
            dict(payment="private"),
        ]:
            authorize(self.f, b, ad, want=422, **fields)
        authorize(self.f, b, ad, minBond="101", want=409)
        authorize(self.f, b, ad, price="7.01", want=409)
        for rail in ("bank", "alipay", "wechat"):
            q = authorize(self.f, b, ad, channel=rail, unit="CNY", amount="14.00")
            self.assertEqual(
                (q["ad"], q["merchant"], q["fiat"], q["amount"], q["quantity"]),
                (ad, mid, "14", "14", "2"),
            )
            decoded = base64.urlsafe_b64decode(q["proof"].split(".")[0] + "==").decode()
            self.assertNotIn("private-payout", decoded)
            self.assertNotIn(b, decoded)
            take(self.f, third, q, want=422)
            take(self.f, b, q, expectedPrice="6", want=422)
            take(self.f, b, q, approved={**public(q), "fiat": "13.99"}, want=422)
            take(self.f, b, q, offerQuote=q["proof"][:-6], want=422)
            take(self.f, b, q, kind="p2p_order", want=422)
            fast = self.preview(b, qty="2", rail=rail)
            take(self.f, b, q, offerQuote=fast["proof"], want=422)
            self.place(b, fast, expressQuote=q["proof"], want=422)
            nonce = uuid.uuid4().hex
            ack = take(self.f, b, q, nonce=nonce)
            oid = ack["id"]
            self.assertEqual(take(self.f, b, q, nonce=nonce), ack)
            take(self.f, b, q, want=409)
            lookup = self.f.api(
                "/c2c/operations/receipt", b, dict(action="create", target=ad), nonce
            )
            self.assertEqual(
                (lookup["owner"], lookup["order"], lookup["item"]), (bid, oid, ack)
            )
            for token in (m, b, self.admin):
                r = self.read(token, oid)
                self.assertEqual(r["offerQuote"], ack["offerQuote"])
                self.assertNotIn("proof", str(r))
                self.assertEqual(
                    r["payinfo"],
                    "" if token == self.admin else "private-payout-" + rail,
                )
            self.read(third, oid, 404)
            self.read(self.support, oid, 404)
            self.f.cmd(
                b, "p2p_step", id=oid, step="paid", payerReference=rail + "-original"
            )
            self.f.cmd(
                m,
                "c2c_record_incoming",
                id=oid,
                revision=0,
                reference=rail + "-original",
                amount="14.00",
                channel=rail,
                received=self.read(b, oid)["created"],
                checked=True,
                source="manual",
            )
            self.f.release(m, oid)
            self.assertEqual(self.read(b, oid)["state"], "filled")
        self.assertEqual(self.wallet(b), 6)
        self.assertEqual(self.wallet(m, "merchant_bond", field="held"), 100)
        self.check_audit(3)

    def test_sell_recipient_version_ad_recipient_edit_and_original_order_snapshot(self):
        m, _ = self.merchant("receipt-version")
        s, _, _ = self.user("taker-selling")
        third, _, _ = self.user("different-receiver")
        bid = self.ad(m, "7", side="buy", rails=("alipay", "bank"))
        authorize(self.f, s, bid, side="sell", payment="payout", want=422)
        self.credit(s, 10)
        fields = {
            "account": "private@pay",
            "qr": "https://qr.alipay.com/OfferPrivate",
            "label": "primary",
        }
        pay = save(self.f, s, change("alipay", fields=fields))

        def preview():
            return authorize(
                self.f, s, bid, side="sell", channel="alipay", payee=ref(pay)
            )

        original = preview()
        new = save(
            self.f,
            s,
            change(
                "alipay",
                action="edit",
                current=pay,
                fields={**fields, "label": "revised"},
            ),
        )
        take(self.f, s, original, payee=ref(pay), want=(409, 422))
        take(self.f, s, original, payee=ref(new), want=409)
        self.assertEqual(self.wallet(s), 10)
        pay = new
        q = preview()
        book = take(self.f, s, q, payee=ref(pay), payment=None)
        self.assertEqual(self.read(m, book["id"])["receivingMethod"]["revision"], 2)
        manual = authorize(self.f, s, bid, side="sell", payment="route-specified")
        take(self.f, s, manual, payment="another-route", want=409)
        other = self.read(
            s, take(self.f, s, manual, payment="route-specified", payee=None)["id"]
        )
        self.assertEqual(
            (other["payinfo"], self.wallet(s, field="held")), ("route-specified", 4)
        )
        shop = save(self.f, m, change("alipay", fields=fields))
        ad = self.f.cmd(
            m,
            "ad",
            price="7",
            side="sell",
            minimum="1",
            maximum="10",
            quantity="10",
            methods=["alipay"],
            payMethods={"alipay": ref(shop)},
        )["id"]
        old = authorize(self.f, third, ad, channel="alipay")
        first = take(self.f, third, old)
        stale = authorize(self.f, third, ad, channel="alipay")
        save(
            self.f,
            m,
            change(
                "alipay",
                action="edit",
                current=shop,
                fields={**fields, "account": "updated-private"},
            ),
        )
        take(self.f, third, stale, want=409)
        self.assertEqual(
            self.read(third, first["id"])["receivingMethod"]["account"],
            fields["account"],
        )
        self.assertNotIn(
            fields["account"], json.dumps(self.read(self.admin, first["id"]))
        )
        self.check_audit(3)

    def test_device_change_repricing_stock_and_collateral_freeze(self):
        m, mid = self.merchant("selected-changing")
        b, _, credentials = self.user("offer-device")
        other, _, _ = self.user("offer-peer")
        ad = self.ad(m, "7", stock="4", high="4")
        old = authorize(self.f, b, ad)
        replacement = uuid.uuid4().hex + uuid.uuid4().hex
        new = self.f.api(
            "/login",
            data={
                **credentials,
                **self.f.email_proof("device", credentials, replacement),
            },
            device=replacement,
        )["token"]
        take(self.f, b, old, want=401)
        self.f.api(
            "/command",
            new,
            booking(old),
            uuid.uuid4().hex,
            device=replacement,
            want=422,
        )
        stale = authorize(self.f, other, ad)
        edition = self.edit(m, self.terms(m, ad), price="7", paymentMinutes=30)
        take(self.f, other, stale, want=409)
        q = authorize(self.f, other, edition["id"], amount="4")
        half = authorize(self.f, other, edition["id"], amount="2")
        first = take(self.f, other, half)
        take(self.f, other, q, want=409)
        self.f.cmd(other, "p2p_step", id=first["id"], step="cancel")
        again = authorize(self.f, other, edition["id"], amount="4")
        self.f.cmd(
            self.admin,
            "user_control",
            target=mid,
            field="frozen",
            value=True,
            reason="复核担保",
        )
        take(self.f, other, again, want=409)
        self.check_audit(1)

    def test_failed_receipt_rolls_back_seller_funds_and_audit_finds_modified_evidence(
        self,
    ):
        m, _ = self.merchant("atomic-ad")
        b, _, _ = self.user("atomic-seller")
        self.credit(b, 10)
        ad = self.ad(m, "7", side="buy")
        q = authorize(self.f, b, ad, side="sell", payment="local-fixture")
        nonce = uuid.uuid4().hex
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "CREATE TRIGGER test_abort BEFORE INSERT ON c2c_offer_receipts BEGIN SELECT RAISE(ABORT,'fixture'); END"
            )
        take(self.f, b, q, nonce=nonce, payment="local-fixture", want=(422, 500))
        with closing(sqlite3.connect(self.f.db)) as db, db:
            self.assertEqual(
                db.execute("SELECT COUNT(*) FROM p2p_orders").fetchone(), (0,)
            )
            self.assertEqual(
                db.execute("SELECT remaining FROM ads WHERE id=?", (ad,)).fetchone(),
                (50 * 10**8,),
            )
            db.execute("DROP TRIGGER test_abort")
        self.assertEqual((self.wallet(b), self.wallet(b, field="held")), (10, 0))
        ack = take(self.f, b, q, nonce=nonce, payment="local-fixture")
        self.check_audit(1)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            for sql in (
                "UPDATE c2c_offer_receipts SET proof=proof",
                "DELETE FROM c2c_offer_receipts",
            ):
                with self.assertRaises(sqlite3.IntegrityError):
                    db.execute(sql)
            db.execute(
                "UPDATE p2p_orders SET payinfo=? WHERE id=?", ("changed", ack["id"])
            )
        self.assertEqual(self.audit()["summary"]["selectedOfferDifferences"], 1)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE p2p_orders SET payinfo=? WHERE id=?",
                ("local-fixture", ack["id"]),
            )
            db.execute("DROP TRIGGER c2c_offer_receipt_retained")
            db.execute("DELETE FROM c2c_offer_receipts")
        self.assertEqual(self.audit()["summary"]["selectedOfferDifferences"], 1)

    def test_expiry_restart_generic_transfer_and_duplicate_across_two_processes(self):
        m, _ = self.merchant("legacy-transfer")
        b, _, _ = self.user("offer-resume")
        ad = self.f.cmd(
            m,
            "ad",
            price="7",
            side="sell",
            minimum="1",
            maximum="10",
            quantity="20",
            method="转账",
            payment="manual-original",
        )["id"]
        fresh = authorize(self.f, b, ad, channel="")
        stale = authorize(self.f, b, ad, channel="")
        nonce = uuid.uuid4().hex
        self.f.stop()
        self.f.start()
        with second_service(self.f) as peer:
            barrier = Barrier(8)

            def run(i):
                barrier.wait(10)
                return take(peer if i % 2 else self.f, b, fresh, nonce=nonce)

            with ThreadPoolExecutor(8) as pool:
                results = list(pool.map(run, range(8)))
            self.assertTrue(all(a == results[0] for a in results))
            self.assertEqual(self.read(b, results[0]["id"])["method"], "转账")
            another = authorize(peer, b, ad, channel="")
            gate = Barrier(8)

            def distinct(i):
                gate.wait(10)
                return take(peer if i % 2 else self.f, b, another, want=(200, 409))

            with ThreadPoolExecutor(8) as pool:
                other = list(pool.map(distinct, range(8)))
            self.assertEqual(sum("id" in a for a in other), 1)
            time.sleep(max(0, stale["expires"] / 1000 - time.time()) + 0.03)
            take(peer, b, stale, want=409)
            self.assertEqual(take(peer, b, fresh, nonce=nonce), results[0])
        self.check_audit(2)
        self.assertEqual(self.wallet(m, field="held"), Decimal("20"))


class SandboxSelectedOffers(AdHelpers):
    sandbox = True

    def test_both_directions_and_three_rails_settle_the_original_quote_exactly(self):
        m, _ = self.merchant("sandbox-shop")
        user, _, _ = self.user("sandbox-customer")
        self.f.cmd(user, "sandbox_fund")
        rails = ("bank", "wechat", "alipay")
        asks = self.ad(m, "7", rails=rails)
        bids = self.ad(m, "7", side="buy", rails=rails)
        for side, ad, buyer, seller in [
            ("buy", asks, user, m),
            ("sell", bids, m, user),
        ]:
            for rail in rails:
                q = authorize(
                    self.f,
                    user,
                    ad,
                    unit="CNY",
                    amount="14.01",
                    channel=rail,
                    side=side,
                    payment="",
                )
                order = take(self.f, user, q, payment="", payee=None)
                self.assertEqual(
                    (q["fiat"], q["quantity"], order["fiat"]),
                    ("14.01", "2.001428", "14.01"),
                )
                self.f.cmd(buyer, "sandbox_pay", id=order["id"])
                self.f.release(seller, order["id"])
                for who in (buyer, seller):
                    receipt = self.read(who, order["id"])
                    self.assertEqual(
                        (receipt["state"], receipt["offerQuote"], receipt["fiat"]),
                        ("filled", order["offerQuote"], "14.01"),
                    )
                    self.assertTrue(receipt["payment"]["reference"])
        self.assertEqual(self.wallet(user), 1000)
        self.assertEqual(self.wallet(m, "merchant_bond", field="held"), 100)
        summary = self.audit()["summary"]
        self.assertEqual(
            (
                summary["selectedOfferOrders"],
                summary["selectedOfferDifferences"],
                summary["mismatches"],
            ),
            (6, 0, 0),
        )
