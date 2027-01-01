"""Ordinary C2C rail receipts and escrow adjudication on isolated Rust services."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from decimal import Decimal
import json
import sqlite3
import subprocess
import uuid

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_c2c_offers import authorize, take
from test_c2c_reviews import ReviewHelpers, receipt_png


class FiatRefunds(ExpressCase):
    def setUp(self):
        super().setUp()
        self.m, self.mid = self.merchant("refund-shop")
        self.b, self.bid, _ = self.user("refund-buyer")
        self.listing = self.ad(self.m, "7", rails=("bank", "wechat", "alipay"))

    def order_id(self, channel):
        return self.f.cmd(
            self.b, "p2p_order", ad=self.listing, quantity="2", channel=channel
        )["id"]

    def evidence(self, token, review, color):
        return ReviewHelpers.upload(self, token, review, receipt_png(color))["id"]

    def terms(self, who, order, review):
        return self.f.api("/c2c/reviews/" + review, who)["fiatRefund"]

    def pay(self, order, source=None, rail="bank"):
        self.f.cmd(self.b, "p2p_step", id=order, step="paid")
        if source:
            stamp = self.read(self.m, order)["created"]
            self.f.cmd(
                self.m,
                "c2c_record_incoming",
                id=order,
                amount="14",
                reference=source,
                channel=rail,
                source="manual",
                revision=0,
                checked=True,
                received=stamp,
            )

    def dispute(self, order):
        item = self.f.cmd(
            self.b, "p2p_step", id=order, step="dispute", reason="请核实退款及托管去向"
        )
        return item["review"], item["ticket"]

    def report(self, order, review, rail="bank", **extra):
        detail = self.terms(self.m, order, review)
        return {
            **dict(
                kind="c2c_refund_report",
                id=order,
                review=review,
                channel=rail,
                expected=detail["expected"],
                originalRoute=True,
                paidReference="ORIG-" + order,
                sentReference="OUT-" + order,
                paidAmount="14",
                amount="14",
                sentAt=detail["earliest"],
                evidence=self.evidence(self.m, review, 91),
            ),
            **extra,
        }

    def confirm(self, order, review):
        info = self.terms(self.b, order, review)
        item = info["latest"]
        return dict(
            kind="c2c_refund_confirm",
            id=order,
            review=review,
            expected=info["expected"],
            channel=info["channel"],
            amount=item["amount"],
            receivedReference="IN-" + order,
            receivedAt=item["sentAt"],
            evidence=self.evidence(self.b, review, 171),
            checked=True,
        )

    def send(self, who, body, want=200, nonce=None, server=None):
        return (server or self.f).api(
            "/command", who, body, nonce or uuid.uuid4().hex, want
        )

    def decide(self, order, review, check=None, step="resolve_refund", want=200):
        return self.f.cmd(
            self.admin,
            "p2p_step",
            id=order,
            review=review,
            step=step,
            refundCheck=check,
            reason="逐笔核实原账户的退款凭证",
            want=want,
        )

    def excess_incoming(self, order, rail="bank", revision=0):
        return dict(kind="c2c_record_incoming", id=order, revision=revision, channel=rail,
                    reference="ORIG-" + order, source="statement", checked=True,
                    received=self.read(self.m, order)["created"], amount="14.09",
                    overpayment={"orderFiat": "14", "excess": "0.09"})

    def test_single_overpayment_three_rails_does_not_change_crypto_and_returns_only_excess(self):
        for rail in ("bank", "alipay", "wechat"):
            with self.subTest(rail=rail):
                order = self.order_id(rail)
                self.pay(order)
                body = self.excess_incoming(order, rail)
                self.send(self.b, body, want=404)
                self.send(self.m, {**body, "overpayment": None}, want=422)
                self.send(self.m, {**body, "overpayment": {"orderFiat": "14", "excess": "0.08"}}, want=422)
                key = uuid.uuid4().hex
                ack = self.send(self.m, body, nonce=key)
                self.assertEqual(ack["overpayment"], body["overpayment"])
                self.assertEqual(self.send(self.m, body, nonce=key), ack)
                before = self.wallet(self.b)
                grant = uuid.uuid4().hex
                proof = self.f.release_proof(self.m, order, grant)
                self.f.cmd(self.m, "p2p_step", id=order, step="release", verification=proof, nonce=grant, want=422)
                with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:
                    release = dict(kind="p2p_step",id=order,step="release",verification={**proof,"overpayment":ack["overpayment"]})
                    replies=list(pool.map(lambda f:self.send(self.m,release,nonce=grant,server=f),(self.f,peer)))
                self.assertEqual(replies[0], replies[1])
                receipt = self.read(self.b, order)
                record = receipt["incoming"]["active"]
                self.assertNotIn("reference", record)
                self.assertEqual((receipt["state"], record["amount"], self.wallet(self.b) - before), ("filled", "14.09", 2))
                review = record["overpayment"]["review"]
                self.assertIn(review, [r["seq"] for r in self.f.api("/c2c/reviews?mine=attention", self.m)["items"]])
                self.assertEqual(self.terms(self.b, order, review)["excessDue"], "0.09")
                self.assertIsNone(self.f.api("/c2c/reviews/" + review, self.m)["shortfall"])
                self.f.cmd(self.admin,"c2c_review_close",review=review,reason="尚未退款",want=422)
                send = self.report(order,review,rail,paidAmount="14.09",amount="0.09")
                self.send(self.m,{**send,"basis":"additional"},want=422)
                self.send(self.m,{**send,"amount":"14.09"},want=422)
                self.send(self.m,send)
                self.send(self.b,self.confirm(order,review))
                check=self.terms(self.m,order,review)["check"]
                self.f.cmd(self.admin,"c2c_review_close",review=review,refundCheck=check,reason="双方已核对九分差额")
                final = self.read(self.b,order)
                self.assertEqual(final["incoming"]["active"]["overpayment"]["reviewState"],"closed")
                self.assertEqual((final["fiatRefund"]["state"],self.wallet(self.b)-before),("applied",2))
        counts=self.audit()["summary"]
        self.assertEqual((counts["overpayments"],counts["openOverpaymentReviews"],counts["mismatches"]),(3,0,0))

    def test_voided_overpayment_and_full_escrow_refund_leave_no_excess_case(self):
        order=self.order_id("bank")
        self.pay(order)
        self.send(self.m,self.excess_incoming(order))
        self.f.cmd(self.m,"c2c_void_incoming",id=order,revision=1,reason="wrong_entry")
        corrected={**self.excess_incoming(order,revision=1),"amount":"14","reference":"CORRECTED"}
        del corrected["overpayment"]
        self.send(self.m,corrected)
        self.f.release(self.m,order)
        self.assertNotIn("overpayment",self.read(self.b,order)["incoming"]["active"])
        order=self.order_id("bank")
        self.pay(order)
        self.send(self.m,self.excess_incoming(order))
        seq,_=self.dispute(order)
        self.decide(order,seq,want=422)
        send=self.report(order,seq,paidAmount="14.09",amount="14.09")
        self.send(self.m,{**send,"amount":"0.09"},want=422)
        self.send(self.m,send)
        self.send(self.b,self.confirm(order,seq))
        self.decide(order,seq,self.terms(self.b,order,seq)["check"])
        r=self.read(self.b,order)
        self.assertEqual((r["state"],r["fiatRefund"]["purpose"],r["incoming"]["active"]["overpayment"]["review"]),("refunded","full",None))
        self.assertEqual(self.audit()["summary"]["mismatches"],0)

    def test_customer_seller_disputed_release_and_separate_later_duplicate_payment(self):
        cash,_,_=self.user("customer-selling")
        self.credit(cash,20)
        ad=self.ad(self.m,"7",side="buy",rails=("alipay",))
        order=self.f.cmd(cash,"p2p_order",ad=ad,quantity="2",channel="alipay",payment="本单收款账户")["id"]
        self.m,self.b=cash,self.m
        self.pay(order)
        self.send(self.m,self.excess_incoming(order,"alipay"))
        escrow,_=self.dispute(order)
        self.decide(order,escrow,step="resolve_release")
        review=self.read(self.m,order)["incoming"]["active"]["overpayment"]["review"]
        self.assertNotEqual(review,escrow)
        self.assertEqual(self.f.api("/c2c/reviews/"+review,self.m)["party"],"seller")
        self.send(self.m,self.report(order,review,"alipay",paidAmount="14.09",amount="0.09"))
        self.send(self.b,self.confirm(order,review))
        self.f.cmd(self.admin,"c2c_review_close",review=review,refundCheck=self.terms(self.b,order,review)["check"],reason="原收款差额核实")
        further=self.f.cmd(self.b,"c2c_after_sale",id=order,issue="overpaid",reason="同一订单还有第二笔独立转账")["review"]
        self.assertNotEqual(further,review)
        self.send(self.m,self.report(order,further,"alipay",basis="additional",paidAmount="19",amount="19",paidReference="SECOND-IN",sentReference="SECOND-OUT"))
        self.send(self.b,{**self.confirm(order,further),"receivedReference":"SECOND-CONFIRMED"})
        self.f.cmd(self.admin,"c2c_review_close",review=further,refundCheck=self.terms(self.b,order,further)["check"],reason="另笔重复款已核对")
        self.assertEqual(self.audit()["summary"]["mismatches"],0)

    def test_excess_bond_requires_buyer_consent_on_current_claim_and_independent_payout(self):
        from test_c2c_ads import AdHelpers

        order=self.order_id("wechat")
        self.pay(order)
        self.send(self.m,self.excess_incoming(order,"wechat"))
        key=uuid.uuid4().hex
        self.f.cmd(self.m,"p2p_step",id=order,step="release",nonce=key,
                   verification={**self.f.release_proof(self.m,order,key),"overpayment":{"orderFiat":"14","excess":"0.09"}})
        seq=self.read(self.b,order)["incoming"]["active"]["overpayment"]["review"]
        ads=AdHelpers()
        ads.f=self.f
        ads.edit(self.m,ads.terms(self.m,self.listing),price="8")
        self.assertEqual(ads.terms(self.m,self.listing)["price"],"8")
        bond=self.terms(self.b,order,seq)["excessBond"]
        self.assertEqual((bond["quantity"],bond["price"]),("0.012858","7"))
        self.f.cmd(self.support,"c2c_review_room",review=seq,party="buyer")
        terms=dict(review=seq,order=order,disposition="bond_only",quantity=bond["quantity"],reason="按本单单价足额处理人民币九分差额")
        self.f.cmd(self.support,"bond_propose",**{**terms,"quantity":"0.012857"},want=422)
        claim=self.f.cmd(self.support,"bond_propose",**terms)["id"]
        approve=dict(id=claim,decision="approved",reason="独立复核实际付款、买方选择与金额")
        self.f.cmd(self.admin,"bond_review",**approve,want=422)
        accept=dict(kind="c2c_excess_bond_accept",id=order,review=seq,claim=claim,quantity=bond["quantity"],price="7",excess="0.09",acceptUsdt=True)
        self.send(self.m,accept,want=422)
        self.send(self.b,{**accept,"excess":"0.1"},want=422)
        self.send(self.b,{**accept,"acceptUsdt":False},want=422)
        self.assertIn(seq,[r["seq"] for r in self.f.api("/c2c/reviews?mine=attention",self.b)["items"]])
        self.send(self.b,accept)
        self.send(self.m,self.report(order,seq,"wechat",paidAmount="14.09",amount="0.09"),want=422)
        self.f.cmd(self.support,"bond_withdraw",id=claim,reason="双方要求重新核对凭证")
        replacement=self.f.cmd(self.support,"bond_propose",**terms)["id"]
        self.send(self.b,accept,want=422)
        self.f.cmd(self.admin,"bond_review",**{**approve,"id":replacement},want=422)
        key=uuid.uuid4().hex
        accept["claim"]=replacement
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:
            a,b=pool.map(lambda srv:self.send(self.b,accept,nonce=key,server=srv),(self.f,peer))
            self.assertEqual(a,b)
            self.assertEqual(a["excessBondConsent"]["quantity"],bond["quantity"])
            approve["id"]=replacement
            key=uuid.uuid4().hex
            outcomes=list(pool.map(lambda srv:srv.cmd(self.admin,"bond_review",nonce=key,**approve),(self.f,peer)))
            self.assertEqual(outcomes[0],outcomes[1])
        result=self.terms(self.b,order,seq)
        self.assertTrue(result["excessBond"]["paid"])
        self.assertEqual((self.wallet(self.b),self.wallet(self.m,"merchant_bond",field="held")),
                         (Decimal("2.012858"),Decimal("99.987142")))
        self.assertTrue(self.read(self.b,order)["incoming"]["active"]["overpayment"]["bondPaid"])
        again=self.f.cmd(self.b,"c2c_after_sale",id=order,issue="overpaid",reason="核对其他付款")["review"]
        self.send(self.m,self.report(order,again,"wechat",paidAmount="14.09",amount="0.09"),want=422)
        self.assertEqual(self.audit()["summary"]["mismatches"],0)

    def test_large_selected_order_retains_whole_cents_through_incoming_refund_and_escrow(
        self,
    ):
        price = "999999999.99"
        ad = self.ad(self.m, price, stock="2", low="1", high="2")
        quote = authorize(self.f, self.b, ad, amount="2", price=price)
        total = "1999999999.98"
        self.assertEqual(quote["fiat"], total)
        order = take(self.f, self.b, quote)["id"]
        self.pay(order)
        reference = "ORIG-" + order
        incoming = dict(
            id=order,
            revision=0,
            reference=reference,
            checked=True,
            channel="bank",
            received=self.read(self.m, order)["created"],
            source="manual",
        )
        for wrong in ("1999999999.97", "1999999999.980001", "92233720368.55"):
            self.f.cmd(
                self.m, "c2c_record_incoming", **incoming, amount=wrong, want=422
            )
        self.f.cmd(self.m, "c2c_record_incoming", **incoming, amount=total)
        review, _ = self.dispute(order)
        report = self.report(order, review, amount=total, paidAmount=total)
        self.send(self.m, {**report, "amount": "1999999999.99"}, want=422)
        self.send(self.m, report)
        confirmation = self.confirm(order, review)
        self.send(self.b, {**confirmation, "amount": "1999999999.97"}, want=422)
        self.send(self.b, confirmation)
        self.decide(order, review, self.terms(self.m, order, review)["check"])
        receipt = self.read(self.b, order)
        self.assertEqual(
            (receipt["state"], receipt["fiat"], receipt["offerQuote"]["quantity"]),
            ("refunded", total, "2"),
        )
        self.assertEqual(self.wallet(self.b), 0)
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_three_rails_require_distinct_receipts_before_escrow_and_replay_survives_restart(
        self,
    ):
        for rail in ("bank", "alipay", "wechat"):
            with self.subTest(rail=rail):
                order = self.order_id(rail)
                self.pay(order, "ORIG-" + order, rail)
                review, _ = self.dispute(order)
                self.decide(order, review, want=422)
                body = self.report(order, review, rail)
                key = uuid.uuid4().hex
                ack = self.send(self.m, body, nonce=key)
                self.assertEqual(ack["owner"], self.mid)
                self.assertNotIn("ORIG-", str(ack))
                self.assertEqual(self.send(self.m, body, nonce=key), ack)
                info = self.terms(self.b, order, review)
                self.assertFalse(self.read(self.m, order)["incoming"]["writable"])
                self.assertEqual(info["latest"]["state"], "reported")
                self.assertNotIn("OUT-", str(info))
                self.assertEqual(
                    next(
                        x
                        for x in self.f.api("/c2c/reviews?mine=attention", self.b)[
                            "items"
                        ]
                        if x["seq"] == review
                    )["refundProgress"],
                    "reported",
                )
                self.decide(order, review, info["check"], want=422)
                self.decide(order, review, info["check"], "resolve_release", 422)
                self.f.cmd(
                    self.m,
                    "c2c_void_incoming",
                    id=order,
                    revision=1,
                    reason="wrong_entry",
                    want=422,
                )
                self.f.cmd(
                    self.b,
                    "c2c_appeal_withdraw",
                    id=order,
                    review=review,
                    restore="paid",
                    want=422,
                )
                verify = self.confirm(order, review)
                self.send(self.b, {**verify, "evidence": body["evidence"]}, 422)
                self.send(
                    self.b,
                    {**verify, "evidence": self.evidence(self.b, review, 91)},
                    422,
                )
                self.send(self.b, {**verify, "amount": "13.99"}, 422)
                self.send(self.b, {**verify, "receivedAt": body["sentAt"] - 1}, 422)
                self.send(self.m, verify, 422)
                self.send(self.b, verify)
                self.assertEqual(self.read(self.b, order)["state"], "disputed")
                self.decide(order, review, info["check"], want=409)
                check = self.terms(self.m, order, review)["check"]
                self.decide(order, review, check, "resolve_release", 422)
                self.decide(order, review, check)
                r = self.read(self.b, order)
                self.assertEqual(
                    (r["state"], r["destination"], r["fiatRefund"]["state"]),
                    ("refunded", "ad", "applied"),
                )
                self.assertTrue(
                    any(
                        e["seq"] == r["fiatRefund"]["settlementEvent"]
                        and e["action"] == "resolve_refund"
                        for e in r["events"]
                    )
                )
                self.f.stop()
                self.f.start()
                self.assertEqual(
                    self.f.api(
                        "/c2c/operations/receipt",
                        self.m,
                        dict(action="refund_report", target=order),
                        key,
                    )["item"],
                    ack,
                )
                self.assertEqual(self.send(self.m, body, nonce=key), ack)
        summary = self.audit()["summary"]
        self.assertEqual(
            (
                summary["fiatRefunds"],
                summary["confirmedFiatRefunds"],
                summary["mismatches"],
            ),
            (3, 3, 0),
        )
        self.assertEqual(self.wallet(self.b), 0)

    def test_versioned_disagreement_history_filters_access_and_two_processes_choose_one_response(
        self,
    ):
        order = self.order_id("bank")
        self.pay(order)
        review, ticket = self.dispute(order)
        other = self.user("observer")[0]
        resource = "/c2c/reviews/" + review + "/refunds"
        self.f.api(resource, other, want=422)
        self.f.api(resource, self.support, want=422)
        self.f.api(resource, want=401)
        body = self.report(order, review)
        self.send(self.m, body)
        current = self.terms(self.m, order, review)["check"]
        contested = dict(
            kind="c2c_refund_contest",
            id=order,
            review=review,
            expected=current,
            reason="暂未实际收到",
        )
        self.send(self.b, contested)
        self.assertTrue(self.f.api("/me", self.m)["appealAttention"])
        self.assertFalse(self.read(self.b, order)["fiatRefund"].get("sellerEvidence"))
        self.f.cmd(self.support, "claim_ticket", id=ticket)
        self.assertEqual(
            self.f.api(resource, self.support)["items"][0]["sentReference"],
            body["sentReference"].upper(),
        )
        self.send(self.m, {**contested, "kind": "c2c_refund_withdraw"}, 409)
        current = self.terms(self.m, order, review)["check"]
        dismiss = {
            **contested,
            "expected": current,
            "kind": "c2c_refund_dismiss",
            "reason": "原汇出凭证填错",
        }
        self.send(self.support, dismiss, 403)
        self.send(self.admin, dismiss)
        self.send(self.m, self.report(order, review))
        check = self.terms(self.m, order, review)["check"]
        withdrawal = {
            **contested,
            "kind": "c2c_refund_withdraw",
            "expected": check,
            "reason": "需要更正",
        }
        confirm = self.confirm(order, review)
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:
            gate = Barrier(2)

            def race(t, cmd, server):
                gate.wait(8)
                return self.send(t, cmd, (200, 409), server=server)

            results = [
                pool.submit(race, self.b, confirm, self.f),
                pool.submit(race, self.m, withdrawal, peer),
            ]
            actual = [f.result() for f in results]
            self.assertEqual(sum("commitment" in r for r in actual), 1)
        newest = self.f.api(resource + "?limit=1", self.b)
        self.assertEqual(newest["next"], 2)
        self.assertNotIn("OUT-", str(newest))
        older = self.f.api(resource + "?before=2&limit=1", self.admin)
        self.assertEqual(
            (older["items"][0]["state"], older["items"][0]["contestReason"]),
            ("dismissed", "暂未实际收到"),
        )
        self.assertIsNone(older["next"])
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_late_payment_and_two_styles_of_overpayment_preserve_original_settlement(
        self,
    ):
        for mode in ("cancelled", "excess", "additional"):
            order = self.order_id("bank")
            if mode == "cancelled":
                self.f.cmd(self.b, "p2p_step", id=order, step="cancel")
                topic = "paid_after_cancel"
            else:
                self.pay(order, ("EXACT-" + order) if mode == "additional" else None)
                self.f.release(self.m, order)
                topic = "overpaid"
            funds = self.wallet(self.b)
            held = self.wallet(self.m, field="held")
            review = self.f.cmd(
                self.b,
                "c2c_after_sale",
                id=order,
                issue=topic,
                reason="核实该笔线下款项",
            )["review"]
            body = self.report(
                order,
                review,
                paidAmount="19.25" if mode == "excess" else "5.25",
                amount="5.25",
                basis="additional" if mode == "additional" else "original",
            )
            self.send(self.m, {**body, "amount": "5.26"}, 422)
            self.send(self.m, body)
            listed = self.f.api("/c2c/reviews?mine=attention&phase=after_sale", self.b)[
                "items"
            ]
            self.assertEqual([x["seq"] for x in listed], [review])
            self.assertFalse(
                self.f.api("/c2c/reviews?mine=attention&phase=escrow", self.b)["items"]
            )
            verify = self.confirm(order, review)
            self.send(self.b, verify)
            self.f.cmd(
                self.admin,
                "c2c_review_close",
                review=review,
                reason="原账户已收款",
                want=409,
            )
            self.f.cmd(
                self.admin,
                "c2c_review_close",
                review=review,
                reason="原账户已收款",
                refundCheck=self.terms(self.b, order, review)["check"],
            )
            data = self.read(self.b, order)
            self.assertEqual(
                data["state"], "cancelled" if mode == "cancelled" else "filled"
            )
            self.assertEqual(
                data["fiatRefund"]["purpose"], "full" if mode == "cancelled" else mode
            )
            self.assertIsNone(data["fiatRefund"]["settlementEvent"])
            self.assertEqual(
                (self.wallet(self.b), self.wallet(self.m, field="held")), (funds, held)
            )
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_frozen_order_and_pending_bond_use_same_version_and_rollback_together(self):
        order = self.order_id("wechat")
        self.pay(order)
        review, ticket = self.dispute(order)
        self.f.cmd(self.support, "claim_ticket", id=ticket)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.mid,
            field="frozen",
            value=True,
            reason="独立核验",
        )

        def propose(check=None):
            return self.f.cmd(
                self.support,
                "bond_propose",
                order=order,
                review=review,
                quantity="0.25",
                disposition="resolve_refund",
                refundCheck=check,
                reason="核实退款及独立担保赔付",
            )["id"]

        claim = propose()
        body = self.report(order, review, "wechat")
        self.send(self.m, body)
        self.send(self.b, self.confirm(order, review))
        fresh = self.terms(self.b, order, review)["check"]
        self.f.cmd(
            self.admin,
            "bond_review",
            id=claim,
            decision="approved",
            reason="旧版提案",
            refundCheck=fresh,
            want=409,
        )
        self.assertEqual(self.wallet(self.b), 0)
        self.f.cmd(
            self.admin,
            "bond_review",
            id=claim,
            decision="rejected",
            reason="须包含双方到账版本",
        )
        claim = propose(fresh)
        self.decide(order, review, fresh, want=422)
        cmd = dict(
            kind="bond_review",
            id=claim,
            decision="approved",
            reason="独立查验原路退款及保证金",
            refundCheck=fresh,
        )
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "CREATE TRIGGER fixture_refund_stop BEFORE INSERT ON c2c_fiat_refund_events WHEN NEW.action='apply' BEGIN SELECT RAISE(ABORT,'fixture settlement fault'); END"
            )
        nonce = uuid.uuid4().hex
        self.send(self.admin, cmd, 500, nonce)
        self.assertEqual(self.terms(self.b, order, review)["check"], fresh)
        self.assertEqual(self.wallet(self.m, "merchant_bond", field="held"), 100)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER fixture_refund_stop")
        self.send(self.admin, cmd, nonce=nonce)
        self.send(self.admin, cmd, nonce=nonce)
        self.assertEqual(self.wallet(self.b), Decimal(".25"))
        self.assertEqual(
            self.wallet(self.m, "merchant_bond", field="held"), Decimal("99.75")
        )
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER c2c_refund_retain_claim")
            db.execute("DELETE FROM c2c_fiat_refund_claims WHERE claim=?", (claim,))
        self.assertEqual(self.audit()["items"][0]["checks"], ["fiat_refund_link"])

    def test_normalized_transfer_reuse_wrong_order_cents_and_immutable_receipt_reconciliation(
        self,
    ):
        order = self.order_id("bank")
        self.pay(order)
        review, _ = self.dispute(order)
        body = self.report(
            order, review, paidReference="ｑａ－１２３４", sentReference="OUT-A"
        )
        for update in (
            dict(channel="alipay"),
            dict(amount="14.001"),
            dict(sentAt=body["sentAt"] - 1),
            dict(originalRoute=False),
            dict(sentReference="QA-1234"),
            dict(basis="additional"),
        ):
            self.send(self.m, {**body, **update}, 422)
        ack = self.send(self.m, body)
        self.send(self.b, self.confirm(order, review))
        self.decide(order, review, self.terms(self.b, order, review)["check"])
        another = self.order_id("bank")
        self.pay(another)
        more, _ = self.dispute(another)
        self.send(self.m, self.report(another, more, paidReference="qa-1234"), 422)
        self.send(self.m, self.report(another, more, sentReference="out-a"), 422)
        self.f.cmd(
            self.m,
            "c2c_record_incoming",
            id=another,
            reference="qa-1234",
            channel="bank",
            revision=0,
            amount="14",
            checked=True,
            source="manual",
            received=self.read(self.m, another)["created"],
            want=409,
        )
        self.send(self.m, self.report(another, more))
        self.send(
            self.b,
            {**self.confirm(another, more), "receivedReference": "in-" + order},
            422,
        )
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute(
                    "UPDATE c2c_fiat_refunds SET state='confirmed' WHERE review=?",
                    (more,),
                )
            db.execute(
                "UPDATE commands SET result='{}' WHERE uid=? AND result LIKE ?",
                (self.mid, "%" + ack["commitment"] + "%"),
            )
            db.execute(
                "UPDATE c2c_evidence SET jpeg=x'0102' WHERE seq=?", (body["evidence"],)
            )
        issues = self.audit()
        self.assertEqual(issues["summary"]["fiatRefundDifferences"], 2)
        self.assertEqual(
            {x["checks"][0] for x in issues["items"]},
            {"fiat_refund_receipt", "fiat_refund_evidence"},
        )

    def test_buy_ad_customer_seller_gets_principal_and_merchant_buyer_confirms_refund(
        self,
    ):
        # The registered U merchant is the buyer for a buy advertisement.
        cash, uid, _ = self.user("regular-seller")
        self.credit(cash, 20)
        ad = self.ad(self.m, "7", side="buy", rails=("alipay",))
        order = self.f.cmd(
            cash,
            "p2p_order",
            ad=ad,
            quantity="2",
            channel="alipay",
            payment="隔离收款账户",
        )["id"]
        self.f.cmd(self.m, "p2p_step", id=order, step="paid")
        review = self.f.cmd(
            cash, "p2p_step", id=order, step="dispute", reason="核对线下账户"
        )["review"]
        self.m, self.b = cash, self.m
        record = self.report(order, review, "alipay")
        self.send(self.m, record)
        self.send(self.b, self.confirm(order, review))
        self.decide(order, review, self.terms(self.b, order, review)["check"])
        self.assertEqual(self.read(cash, order)["destination"], "seller")
        self.assertEqual(self.wallet(cash), 20)
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_after_sale_acceptance_needs_current_version_and_archives_reviewable_evidence(
        self,
    ):
        from test_ledger_recovery import command
        from fixture import BIN

        order = self.order_id("bank")
        self.f.cmd(self.b, "p2p_step", id=order, step="cancel")
        seq = self.f.cmd(
            self.b,
            "c2c_after_sale",
            id=order,
            issue="paid_after_cancel",
            reason="补充付款",
        )["review"]
        terms = "原支付账户已收到退回的人民币"
        self.f.cmd(self.m, "c2c_agreement", review=seq, terms=terms)
        agreement = self.f.api("/c2c/reviews/" + seq, self.b)["review"]["agreement"][
            "id"
        ]
        self.send(self.m, self.report(order, seq))
        self.f.cmd(
            self.b,
            "c2c_accept_agreement",
            review=seq,
            agreement=agreement,
            refundCheck={"revision": 1, "state": "reported"},
            want=422,
        )
        self.send(self.b, self.confirm(order, seq))
        self.f.cmd(
            self.b, "c2c_accept_agreement", review=seq, agreement=agreement, want=409
        )
        self.f.cmd(
            self.b,
            "c2c_accept_agreement",
            review=seq,
            agreement=agreement,
            refundCheck=self.terms(self.b, order, seq)["check"],
        )
        self.assertEqual(
            self.f.api("/c2c/reviews/" + seq, self.b)["review"]["result"], "agreement"
        )
        f = self.f
        key = f.path / "recovery.key"
        bundle = f.path / "archive"
        review_db = f.path / "review-host"
        recipient = command(f, "ledger-recovery-key", key)["recipient"]
        pin = command(f, "ledger-backup-authority")["authority"]
        command(f, "backup-ledger", recipient, bundle)
        restored = command(f, "restore-ledger", bundle, pin, key, review_db)
        self.assertEqual((restored["mismatches"], restored["state"]), (0, "review"))
        environment = {**f.env, "EXCHANGE_DB": str(review_db / "exchange.sqlite3")}
        audit = subprocess.run(
            [BIN, "audit-c2c"],
            env=environment,
            capture_output=True,
            text=True,
            check=True,
        )
        summary = json.loads(audit.stdout.splitlines()[-1])["summary"]
        self.assertEqual(
            (summary["confirmedFiatRefunds"], summary["fiatRefundDifferences"]), (1, 0)
        )
        with closing(sqlite3.connect(review_db / "exchange.sqlite3")) as db, db:
            self.assertEqual(
                db.execute("SELECT count(*) FROM c2c_fiat_refund_events").fetchone()[0],
                3,
            )
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute("UPDATE c2c_fiat_refunds SET state=state")

    def test_new_device_revokes_old_customers_access_to_pending_refund_and_receipt(
        self,
    ):
        token, uid, credentials = self.user("refund-new-device")
        self.b, self.bid = token, uid
        order = self.order_id("bank")
        self.pay(order)
        review, _ = self.dispute(order)
        self.send(self.m, self.report(order, review))
        body = self.confirm(order, review)
        nonce = uuid.uuid4().hex
        self.f.stop()
        self.f.start()
        new_device = uuid.uuid4().hex + uuid.uuid4().hex
        proof = self.f.email_proof("device", credentials, new_device)
        fresh = self.f.api("/login", data={**credentials, **proof}, device=new_device)[
            "token"
        ]
        self.send(token, body, 401, nonce)
        self.f.api("/c2c/reviews/" + review + "/refunds", token, want=401)
        self.f.api(
            "/c2c/reviews/" + review + "/evidence/" + body["evidence"], token, want=401
        )
        result = self.f.api("/command", fresh, body, nonce, device=new_device)
        self.f.api(
            "/c2c/operations/receipt",
            token,
            dict(action="refund_confirm", target=order),
            nonce,
            401,
        )
        found = self.f.api(
            "/c2c/operations/receipt",
            fresh,
            dict(action="refund_confirm", target=order),
            nonce,
            device=new_device,
        )
        self.assertEqual((found["owner"], found["item"]), (uid, result))
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)


class SandboxRefunds(ExpressCase):
    sandbox = True

    def test_dedicated_payment_service_owns_sandbox_refunds(self):
        m, _ = self.merchant("sandbox-refund")
        b, _, _ = self.user("sandbox-cash")
        self.f.cmd(b, "sandbox_fund")
        ad = self.ad(m, "7", rails=("wechat",))
        order = self.f.cmd(b, "p2p_order", ad=ad, channel="wechat", quantity="1")["id"]
        self.f.cmd(b, "sandbox_pay", id=order)
        seq = self.f.cmd(
            b, "p2p_step", id=order, step="dispute", reason="核对联调原路退回"
        )["review"]
        self.assertIsNone(self.f.api("/c2c/reviews/" + seq, b)["fiatRefund"])
        self.f.cmd(m, "c2c_refund_report", review=seq, id=order, want=422)
        self.f.cmd(
            self.admin,
            "p2p_step",
            id=order,
            review=seq,
            step="resolve_refund",
            reason="查看联调通道回执",
        )
        data = self.read(b, order)
        self.assertTrue(data["payment"]["refund"])
        self.assertEqual(
            (data["state"], self.audit()["summary"]["fiatRefunds"]), ("refunded", 0)
        )
