"""Two independent fiat receipts in C2C escrow and post-release short-payment reviews."""

from concurrent.futures import ThreadPoolExecutor
import time
import uuid

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
import test_c2c_fiat_refunds as refunds
from test_ledger_recovery import command


class Shortfalls(ExpressCase):
    order_id = refunds.FiatRefunds.order_id
    evidence = refunds.FiatRefunds.evidence
    send = refunds.FiatRefunds.send
    terms = refunds.FiatRefunds.terms
    report = refunds.FiatRefunds.report
    confirm = refunds.FiatRefunds.confirm

    def setUp(self):
        super().setUp()
        self.m, self.mid = self.merchant("short-shop")
        self.b, self.bid, self.creds = self.user("short-buyer")
        self.listing = self.ad(self.m, "7", rails=("bank", "wechat", "alipay"))

    def start(self, rail="bank", after=False):
        o = self.order_id(rail)
        self.f.cmd(self.b, "p2p_step", id=o, step="paid")
        if after:
            self.f.release(self.m, o)
            x = self.f.cmd(
                self.m,
                "c2c_after_sale",
                id=o,
                issue="underpaid",
                reason="查到实收少于订单金额",
            )
        else:
            x = self.f.cmd(
                self.m,
                "p2p_step",
                id=o,
                step="dispute",
                issue="amount_difference",
                reason="请核对差额",
            )
        return o, x["review"]

    def info(self, review, token=None):
        return self.f.api("/c2c/reviews/" + review, token or self.m)["shortfall"]

    def body(self, order, review, action, rev, **args):
        return (
            dict(kind="c2c_short_" + action, id=order, review=review, revision=rev)
            | args
        )

    def bill(
        self, order, review, action, rev, who, color, amount, ref, rail="bank", **extra
    ):
        return self.body(
            order,
            review,
            action,
            rev,
            channel=rail,
            checked=True,
            amount=amount,
            reference=ref,
            happened=int(time.time()),
            evidence=self.evidence(who, review, color),
            **extra,
        )

    def settle(self, o, r, rail="bank", ref=None):
        report = self.bill(
            o, r, "report", 0, self.m, 40, "10.01", ref or "FIRST-" + o, rail
        )
        self.send(self.m, report)
        self.send(
            self.b,
            self.body(o, r, "accept", 1, amount="3.99", original="10.01", checked=True),
        )
        path = f"/c2c/reviews/{r}/shortfall/payment?revision=2"
        p = self.f.api(path, self.b)
        self.assertEqual(
            (p["owner"], p["order"], p["amount"], p["channel"]),
            (self.bid, o, "3.99", rail),
        )
        self.assertTrue(p["instructions"] or p["payee"])
        for snoop in (self.m, self.support, self.admin):
            self.f.api(path, snoop, want=422)
        pay = self.bill(o, r, "sent", 2, self.b, 90, "3.99", "WIRE-" + o, rail)
        self.send(self.b, pay)
        self.f.api(path, self.b, want=422)
        confirm = self.bill(
            o,
            r,
            "confirm",
            3,
            self.m,
            175,
            "3.99",
            "BANK-" + o,
            rail,
            checkedDifference=True,
        )
        ack = self.send(self.m, confirm)
        self.assertEqual(ack["state"], "confirmed")
        self.assertEqual(self.info(r)["confirmed"]["amount"], "3.99")
        return {"revision": 4, "state": "confirmed"}

    def test_three_channels_preserve_escrow_then_seller_reauthorizes_for_two_actual_receipts(
        self,
    ):
        for rail in ("bank", "wechat", "alipay"):
            o, r = self.start(rail)
            before = self.wallet(self.b)
            check = self.settle(o, r, rail)
            self.assertEqual(self.wallet(self.b), before)
            head = self.f.api("/c2c/orders/" + o, self.b)["shortfall"]
            self.assertEqual(
                (head["original"]["amount"], head["confirmed"]["amount"]),
                ("10.01", "3.99"),
            )
            self.assertNotIn("FIRST-", head["original"]["reference"])
            self.assertIsNone(head["original"]["evidence"])
            withdraw = dict(id=o, review=r, restore="paid", shortfallCheck=check)
            self.f.cmd(self.m, "c2c_appeal_withdraw", **withdraw)
            nonce = uuid.uuid4().hex
            code = self.f.release_proof(self.m, o, nonce)
            self.f.cmd(
                self.m, "p2p_step", id=o, step="release", verification=code, nonce=nonce
            )
            self.assertEqual(self.wallet(self.b), before + 2)
        z = command(self.f, "audit-c2c")["summary"]
        self.assertEqual(
            (z["shortfallEvents"], z["shortfallsConfirmed"], z["mismatches"]),
            (12, 3, 0),
        )

    def test_after_sale_declarations_confirm_original_payment_without_second_usdt_credit(
        self,
    ):
        o, r = self.start(after=True)
        before = self.wallet(self.b)
        check = self.settle(o, r)
        self.assertEqual(self.wallet(self.b), before)
        self.f.cmd(self.b, "c2c_agreement", review=r, terms="已补齐线下差额")
        agreement = self.f.api("/c2c/reviews/" + r, self.m)["review"]["agreement"]["id"]
        self.f.cmd(
            self.m, "c2c_accept_agreement", review=r, agreement=agreement, want=409
        )
        self.f.cmd(
            self.m,
            "c2c_accept_agreement",
            review=r,
            agreement=agreement,
            shortfallCheck=check,
        )
        self.assertEqual(self.wallet(self.b), before)
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def test_stale_versions_wrong_amount_different_party_and_same_evidence_fail_atomically(
        self,
    ):
        o, r = self.start()
        first = self.bill(o, r, "report", 0, self.m, 40, "10", "first-1111")
        self.send(self.b, first, 403)
        self.send(self.m, first | dict(amount="14"), 422)
        self.send(self.m, first)
        self.send(self.m, first, (409, 422))
        self.f.cmd(
            self.admin,
            "p2p_step",
            id=o,
            review=r,
            step="resolve_release",
            shortfallCheck=dict(revision=1, state="reported"),
            want=422,
        )
        self.f.cmd(
            self.m,
            "c2c_appeal_withdraw",
            id=o,
            review=r,
            restore="paid",
            want=(409, 422),
        )
        self.send(
            self.b,
            self.body(o, r, "accept", 1, original="9", amount="5", checked=True),
            422,
        )
        self.send(
            self.b,
            self.body(o, r, "accept", 1, original="10", amount="4", checked=True),
        )
        sent = self.bill(o, r, "sent", 2, self.b, 88, "4", "sent-2222")
        self.send(self.b, sent | dict(amount="3.99"), 422)
        self.send(self.b, sent | dict(reference="first-1111"), 422)
        self.send(self.b, sent)
        conf = self.bill(
            o, r, "confirm", 3, self.m, 88, "4", "recv-3333", checkedDifference=True
        )
        self.send(self.m, conf, 422)
        conf = self.bill(
            o, r, "confirm", 3, self.m, 174, "4", "recv-3333", checkedDifference=True
        )
        self.send(self.m, conf | dict(reference="first-1111"), 422)
        self.send(self.m, conf | dict(checkedDifference=False), 422)
        self.send(self.m, self.body(o, r, "contest", 3, reason="补款尚未显示"))
        self.send(self.m, conf, 409)
        self.send(self.m, conf | dict(revision=4))
        self.f.cmd(
            self.admin,
            "p2p_step",
            id=o,
            review=r,
            step="resolve_release",
            shortfallCheck=dict(revision=5, state="confirmed"),
            reason="双方已核实",
        )
        self.assertEqual(self.wallet(self.b), 2)
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def test_concurrent_commands_restart_staff_privacy_and_no_reuse(self):
        o, r = self.start()
        b = self.bill(o, r, "report", 0, self.m, 40, "8", "ORIG-1111")
        nonce = uuid.uuid4().hex
        with second_service(self.f) as peer, ThreadPoolExecutor(8) as ex:
            rows = list(
                ex.map(
                    lambda i: self.send(
                        self.m, b, nonce=nonce, server=peer if i % 2 else self.f
                    ),
                    range(8),
                )
            )
        self.assertTrue(all(v == rows[0] for v in rows))
        self.f.stop()
        self.f.start()
        self.assertEqual(self.send(self.m, b, nonce=nonce), rows[0])
        self.assertIsNone(self.info(r, self.support))
        path = "/c2c/reviews/" + r + "/shortfall/history"
        self.f.api(path, self.support, want=403)
        stranger, _, _ = self.user("short-other")
        self.f.api(path, stranger, want=(403, 422))
        o2, r2 = self.start()
        self.send(
            self.m,
            self.bill(o2, r2, "report", 0, self.m, 98, "12", "ｏｒｉｇ-1111"),
            409,
        )
        withdrawn = self.send(
            self.m, self.body(o, r, "withdraw", 1, reason="关联了错误订单")
        )
        self.assertEqual(withdrawn["state"], "withdrawn")
        self.send(self.m, self.bill(o2, r2, "report", 0, self.m, 87, "12", "ORIG-1111"))
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def return_fiat(self, o, r, amount, raw_ref, *, basis="original", pair=None):
        report = self.report(
            o,
            r,
            paidReference=raw_ref,
            sentReference="OUT-" + o + "-" + r,
            paidAmount=amount,
            amount=amount,
            sentAt=int(time.time()),
            basis=basis,
        )
        if pair:
            report["shortfallSource"] = {
                k: pair[k] for k in ("review", "revision", "original", "supplement")
            }
            self.send(
                self.m,
                report
                | {"shortfallSource": {**report["shortfallSource"], "revision": 0}},
                422,
            )
        self.send(self.m, report)
        self.send(
            self.b, {**self.confirm(o, r), "receivedReference": "IN-" + o + "-" + r}
        )
        return self.terms(self.b, o, r)["check"]

    def test_refund_actual_first_payment_before_buyer_sends_supplement(self):
        o, r = self.start()
        self.send(self.m, self.bill(o, r, "report", 0, self.m, 40, "10", "FIRST-" + o))
        self.send(self.b, self.body(o, r, "contest", 1, reason="请退回原实付金额"))
        short = dict(revision=2, state="contested")
        self.f.cmd(
            self.admin,
            "p2p_step",
            id=o,
            review=r,
            step="resolve_refund",
            shortfallCheck=short,
            want=422,
        )
        self.send(
            self.m,
            self.report(
                o,
                r,
                paidAmount="14",
                paidReference="FIRST-" + o,
                sentAt=int(time.time()),
            ),
            422,
        )
        check = self.return_fiat(o, r, "10", "FIRST-" + o)
        self.f.cmd(
            self.admin,
            "p2p_step",
            id=o,
            review=r,
            step="resolve_refund",
            refundCheck=check,
            shortfallCheck=short,
            reason="核实全额退回首次实收",
        )
        self.assertEqual(self.f.api("/c2c/orders/" + o, self.b)["state"], "refunded")
        self.assertEqual(self.wallet(self.b), 0)
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def test_full_paired_refund_reconciles_in_current_and_later_appeals(self):
        for withdraw in (False, True):
            o, first = self.start()
            short = self.settle(o, first)
            r = first
            if withdraw:
                self.f.cmd(
                    self.m,
                    "c2c_appeal_withdraw",
                    id=o,
                    review=first,
                    restore="paid",
                    shortfallCheck=short,
                )
                r = self.f.cmd(
                    self.b,
                    "p2p_step",
                    id=o,
                    step="dispute",
                    reason="退回原订单两笔款项",
                )["review"]
                short = None
            self.f.cmd(
                self.admin,
                "p2p_step",
                id=o,
                review=r,
                step="resolve_refund",
                shortfallCheck=short,
                want=422,
            )
            data = self.terms(self.m, o, r)
            pair = data["paired"]
            self.assertEqual(pair["review"], first)
            check = self.return_fiat(
                o, r, "14", pair["firstReference"], basis="combined", pair=pair
            )
            self.f.cmd(
                self.admin,
                "p2p_step",
                id=o,
                review=r,
                step="resolve_refund",
                refundCheck=check,
                shortfallCheck=short,
                reason="已核验两笔全部退回",
            )
            order = self.f.api("/c2c/orders/" + o, self.b)
            self.assertEqual(
                (
                    order["fiatRefund"]["purpose"],
                    order["fiatRefund"]["shortfallSource"]["original"],
                    order["state"],
                ),
                ("combined", "10.01", "refunded"),
            )
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def test_after_sale_separate_third_overpayment_has_its_own_return_without_moving_crypto(
        self,
    ):
        o, r = self.start(after=True)
        short = self.settle(o, r)
        info = self.terms(self.m, o, r)
        pair = info["paired"]
        check = self.return_fiat(
            o, r, "2.01", "THIRD-" + o, basis="additional", pair=pair
        )
        self.f.cmd(
            self.admin,
            "c2c_review_close",
            review=r,
            refundCheck=check,
            shortfallCheck=short,
            reason="买方核实另付的一笔已原路退回",
        )
        self.assertEqual(self.wallet(self.b), 2)
        self.assertEqual(
            self.f.api("/c2c/orders/" + o, self.b)["fiatRefund"]["purpose"],
            "additional",
        )
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def test_original_payee_version_and_qr_are_private_when_shortfall_is_accepted(self):
        from test_c2c_payees import change, ref, save

        payee = save(
            self.f,
            self.m,
            change(
                "alipay",
                fields=dict(
                    label="门店",
                    account="SAMPLE-1111",
                    qr="https://qr.alipay.com/SampleTestA",
                ),
            ),
        )
        self.listing = self.f.cmd(
            self.m,
            "ad",
            price="7",
            side="sell",
            minimum="1",
            maximum="4",
            quantity="8",
            methods=["alipay"],
            payMethods={"alipay": ref(payee)},
        )["id"]
        o = self.order_id("alipay")
        original = self.f.api("/c2c/orders/" + o + "/payment-qr", self.b)["base64"]
        self.f.cmd(self.b, "p2p_step", id=o, step="paid", payerReference="BUYER-FIRST")
        r = self.f.cmd(
            self.m,
            "p2p_step",
            id=o,
            step="dispute",
            issue="amount_difference",
            reason="核对不足差额",
        )["review"]
        self.send(
            self.m,
            self.bill(o, r, "report", 0, self.m, 41, "10", "RECV-FIRST", "alipay"),
        )
        save(
            self.f,
            self.m,
            change(
                "alipay",
                action="edit",
                current=payee,
                fields=dict(
                    label="门店",
                    account="SAMPLE-2222",
                    qr="https://qr.alipay.com/SampleTestB",
                ),
            ),
        )
        self.send(
            self.b,
            self.body(o, r, "accept", 1, original="10", amount="4", checked=True),
        )
        path = f"/c2c/reviews/{r}/shortfall/payment?revision=2"
        instructions = self.f.api(path, self.b)
        self.assertEqual(instructions["payee"]["account"], "SAMPLE-1111")
        self.assertEqual(instructions["qr"]["base64"], original)
        self.f.api(path, self.support, want=(403, 422))
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.mid,
            field="frozen",
            value=True,
            reason="隔离核验",
        )
        self.f.api(path, self.b, want=(403, 422))
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.mid,
            field="frozen",
            value=False,
            reason="复核通过",
        )
        self.assertEqual(self.f.api(path, self.b)["payee"]["revision"], 1)
        topup = self.bill(o, r, "sent", 2, self.b, 120, "4", "BUYER-FIRST", "alipay")
        self.send(self.b, topup, 422)
        self.send(self.b, topup | dict(reference="BUYER-TOPUP"))
        self.f.api(path, self.b, want=422)
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def test_uncertain_response_abandon_and_admin_resolution_keep_only_current_case_version(
        self,
    ):
        o, r = self.start()
        original = self.bill(o, r, "report", 0, self.m, 31, "7", "FIRST-ABC")
        scope = dict(action="short_report", target=o)
        unused = uuid.uuid4().hex
        self.assertEqual(
            self.f.api("/c2c/operations/abandon", self.m, scope, unused)["status"],
            "abandoned",
        )
        self.send(self.m, original, (409, 422), nonce=unused)
        key = uuid.uuid4().hex
        ack = self.send(self.m, original, nonce=key)
        self.assertEqual(
            self.f.api("/c2c/operations/receipt", self.m, scope, key)["item"], ack
        )
        self.send(self.support, self.body(o, r, "dismiss", 1, reason="非管理员"), 403)
        self.send(
            self.admin, self.body(o, r, "dismiss", 1, reason="核对后发现关联了错误订单")
        )
        self.f.cmd(
            self.admin,
            "p2p_step",
            id=o,
            review=r,
            step="resolve_release",
            shortfallCheck={"revision": 1, "state": "reported"},
            want=409,
        )
        self.assertEqual(self.wallet(self.b), 0)
        self.f.cmd(
            self.admin,
            "p2p_step",
            id=o,
            review=r,
            step="resolve_release",
            shortfallCheck={"revision": 2, "state": "dismissed"},
            reason="核对实际足额的原始收款",
        )
        self.assertEqual(self.wallet(self.b), 2)
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def test_frozen_merchant_requires_two_staff_and_pins_partial_payment_receipts(self):
        order, review = self.start()
        check = self.settle(order, review)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.mid,
            field="frozen",
            value=True,
            reason="托管安全复核",
        )
        case = self.f.api("/c2c/reviews/" + review, self.m)
        self.assertTrue(case["review"]["restricted"])
        self.f.cmd(
            self.admin,
            "p2p_step",
            id=order,
            review=review,
            step="resolve_release",
            shortfallCheck=check,
            reason="单人尝试",
            want=(403, 422),
        )
        self.f.cmd(self.support, "claim_ticket", id=case["ticket"])
        proposal = dict(
            order=order,
            review=review,
            quantity="0",
            disposition="resolve_release",
            shortfallCheck=check,
            reason="买方和卖方已分别核实差额",
        )
        self.f.cmd(
            self.support, "bond_propose", **{**proposal, "quantity": "0.25"}, want=422
        )
        claim = self.f.cmd(self.support, "bond_propose", **proposal)["id"]
        approval = dict(id=claim, decision="approved", reason="独立核对两笔实收")
        self.f.cmd(self.admin, "bond_review", **approval, want=409)
        self.assertEqual(self.wallet(self.b), 0)
        nonce = uuid.uuid4().hex
        with ThreadPoolExecutor(4) as pool:
            result = list(
                pool.map(
                    lambda _: self.f.cmd(
                        self.admin,
                        "bond_review",
                        **approval,
                        shortfallCheck=check,
                        nonce=nonce,
                    ),
                    range(4),
                )
            )
        self.assertTrue(all(row == result[0] for row in result))
        self.assertEqual(self.wallet(self.b), 2)
        self.assertEqual(self.wallet(self.m, "merchant_bond", field="held"), 100)
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def test_after_sale_corrects_the_same_original_full_declaration_and_keeps_both_records(
        self,
    ):
        order = self.order_id("bank")
        self.f.cmd(self.b, "p2p_step", id=order, step="paid")
        self.f.cmd(
            self.m,
            "c2c_record_incoming",
            id=order,
            revision=0,
            reference="INITIAL-CREDIT",
            channel="bank",
            amount="14",
            checked=True,
            source="manual",
            received=int(time.time()),
        )
        self.f.release(self.m, order)
        review = self.f.cmd(
            self.m,
            "c2c_after_sale",
            id=order,
            issue="underpaid",
            reason="同一笔实际入账金额少于原声明",
        )["review"]
        report = self.bill(
            order, review, "report", 0, self.m, 41, "10", "INITIAL-CREDIT"
        )
        self.send(self.m, report, 422)
        self.send(
            self.m,
            {**report, "reference": "SOME-OTHER-ORDER", "correctsFull": True},
            422,
        )
        self.send(self.m, {**report, "correctsFull": True})
        info = self.info(review, self.b)
        self.assertTrue(info["original"]["correctsFull"])
        self.assertIsNone(info["priorFull"]["reference"])
        self.send(
            self.b,
            self.body(
                order, review, "accept", 1, original="10", amount="4", checked=True
            ),
        )
        self.send(
            self.b, self.bill(order, review, "sent", 2, self.b, 110, "4", "SUPPLEMENT")
        )
        self.send(
            self.m,
            self.bill(order, review, "confirm", 3, self.m, 197, "4", "SUPPLEMENT"),
        )
        receipt = self.f.api("/c2c/orders/" + order, self.m)
        self.assertEqual(receipt["shortfall"]["confirmed"]["amount"], "4")
        self.assertEqual(receipt["incoming"]["revision"], 1)
        self.assertEqual(self.wallet(self.b), 2)
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def test_merchant_buy_ad_uses_customer_receiving_account_and_merchant_payer(self):
        merchant, merchant_id = self.m, self.mid
        seller, seller_id = self.b, self.bid
        self.credit(seller, 20)
        listing = self.ad(merchant, "7", side="buy", rails=("alipay",))
        order = self.f.cmd(
            seller,
            "p2p_order",
            ad=listing,
            quantity="2",
            channel="alipay",
            payment="卖方原订单收款说明",
        )["id"]
        self.f.cmd(merchant, "p2p_step", id=order, step="paid")
        review = self.f.cmd(
            seller,
            "p2p_step",
            id=order,
            step="dispute",
            issue="amount_difference",
            reason="核实买入广告的付款",
        )["review"]
        before = self.wallet(merchant)
        self.m, self.mid = seller, seller_id
        self.b, self.bid = merchant, merchant_id
        check = self.settle(order, review, "alipay")
        self.f.cmd(
            self.admin,
            "p2p_step",
            id=order,
            review=review,
            step="resolve_release",
            shortfallCheck=check,
            reason="商家已付足",
        )
        self.assertEqual(self.wallet(seller), 18)
        self.assertEqual(self.wallet(merchant), before + 2)
        self.assertEqual(self.wallet(merchant, "merchant_bond", field="held"), 100)
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def test_unrelated_late_transfer_after_escrow_refund_can_be_returned_once(self):
        for paired in (False, True):
            o, r = self.start()
            if paired:
                short = self.settle(o, r)
                source = self.terms(self.m, o, r)["paired"]
                check = self.return_fiat(
                    o, r, "14", source["firstReference"], basis="combined", pair=source
                )
            else:
                self.send(
                    self.m, self.bill(o, r, "report", 0, self.m, 41, "10", "FIRST-" + o)
                )
                short = dict(revision=1, state="reported")
                check = self.return_fiat(o, r, "10", "FIRST-" + o)
            self.f.cmd(
                self.admin,
                "p2p_step",
                id=o,
                review=r,
                step="resolve_refund",
                shortfallCheck=short,
                refundCheck=check,
                reason="原订单退款已收到",
            )
            later = self.f.cmd(
                self.b,
                "c2c_after_sale",
                id=o,
                issue="overpaid",
                reason="已退币后又误付了一笔",
            )["review"]
            source = self.terms(self.m, o, later)["paired"]
            if paired:
                self.assertEqual(source["refundBasis"], "additional")
            bad = self.report(
                o,
                later,
                paidReference="OUT-" + o + "-" + r,
                paidAmount="2",
                amount="2",
                sentAt=int(time.time()),
                sentReference="UNUSED-" + later,
            )
            if paired:
                bad.update(
                    basis="additional",
                    shortfallSource={
                        k: source[k]
                        for k in ("review", "revision", "original", "supplement")
                    },
                )
            self.send(self.m, bad, 422)
            check = self.return_fiat(
                o,
                later,
                "2",
                "LATE-" + o,
                basis="additional" if paired else "original",
                pair=source,
            )
            self.f.cmd(
                self.admin,
                "c2c_review_close",
                review=later,
                refundCheck=check,
                reason="独立款项已汇回",
            )
            self.assertEqual(self.wallet(self.b), 0)
            self.assertEqual(
                self.f.api("/c2c/orders/" + o, self.b)["state"], "refunded"
            )
            self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)

    def test_offline_audit_identifies_missing_shortfall_view_on_a_private_archive(self):
        import json
        import os
        import sqlite3
        import subprocess
        from contextlib import closing
        from fixture import BIN

        order, review = self.start()
        self.send(
            self.m,
            self.bill(order, review, "report", 0, self.m, 43, "10", "ORIGINAL-1"),
        )
        archive = self.f.path / "incomplete-copy.sqlite3"
        with (
            closing(sqlite3.connect(self.f.db)) as source,
            closing(sqlite3.connect(archive)) as target,
        ):
            source.backup(target)
            target.execute("DROP VIEW c2c_shortfall_pairs")
        result = subprocess.run(
            [BIN, "audit-c2c"],
            env={**self.f.env, "EXCHANGE_DB": os.fspath(archive)},
            text=True,
            capture_output=True,
            timeout=15,
        )
        self.assertNotEqual(result.returncode, 0)
        report = [json.loads(line) for line in result.stdout.splitlines()]
        self.assertTrue(
            any(
                "shortfall_dependency_missing" in row.get("account", {}).get("checks", [])
                for row in report
            )
        )
        self.assertEqual(report[-1]["summary"]["shortfallDifferences"], 1)
        self.assertEqual(command(self.f, "audit-c2c")["summary"]["mismatches"], 0)
