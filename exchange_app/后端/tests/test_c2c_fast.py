"""Merchant fast settlement, full double-entry collateral and independent OOB consent."""

import sqlite3
import math
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier
from fast_guarantee_fixture import RAILS, authorize, body_for, listing, open_appeal, order_proof, settle
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_c2c_reviews import ReviewHelpers


def mature(f, review):
    # Boundary setup in this private fixture. run_c2c_fast.py also waits for real deadlines.
    with closing(sqlite3.connect(f.db)) as db, db:
        db.execute(
            "UPDATE c2c_reviews SET reply_due_ms=? WHERE seq=? AND appeal_stage='reply'",
            (int(time.time() * 1000) - 2, review),
        )


class FastGuarantees(ExpressCase):
    def setUp(self):
        super().setUp()
        self.m, self.mid = self.merchant("fast-merchant")
        self.peer, self.pid, _ = self.user("fast-counterparty")
        self.credit(self.peer, 200)

    def due(self, side="sell", amount="2", rail="bank", ad=None,peer=None):
        o, r, p = open_appeal(
            self, self.m, peer or self.peer, ad or listing(self.f, self.m, side), side, rail, amount
        )
        mature(self.f, r)
        return o, r, p

    def topup(self, amount, posted="100", wanted=200, nonce=None):
        return self.f.cmd(
            self.m,
            "merchant_bond_topup",
            quantity=amount,
            expectedRequired="100",
            expectedPosted=posted,
            want=wanted,
            nonce=nonce,
        )

    def test_fast_merchant_buyer_keeps_guarantee_on_automatic_excess_refund_case(self):
        order,escrow,photo=self.due("buy",rail="wechat")
        stamp=self.read(self.peer,order)["created"]
        self.f.cmd(self.peer,"c2c_record_incoming",id=order,revision=0,channel="wechat",checked=True,
                   checkedDifference=True,reference="SHOP-PAID-TO-ME",received=stamp,source="manual",
                   amount="15.23",overpayment={"orderFiat":"14","excess":"1.23"})
        guarantee=settle(self.f,self.m,order,photo)
        self.assertEqual(guarantee["quantity"],"2")
        record=self.read(self.m,order)["incoming"]["active"]["overpayment"]
        seq=record["review"]
        self.assertNotEqual(seq,escrow)
        refund=self.f.api("/c2c/reviews/"+seq,self.m)["fiatRefund"]
        self.assertEqual(refund["excessDue"],"1.23")
        self.assertIsNone(refund["excessBond"])
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT h.order_id,h.ended_ms FROM c2c_fast_cases x JOIN c2c_fast_holds h ON h.seq=x.hold WHERE x.review=?",(seq,)).fetchone(),(order,None))
        self.assertEqual(self.audit()["summary"]["mismatches"],0)

    def test_six_rails_directions_wallet_destinations_sharing_and_paging(self):
        merchant_start = self.wallet(self.m)
        stranger, _, _ = self.user("fast-uninvolved")
        records = []
        for side in ("sell", "buy"):
            ad = listing(self.f, self.m, side)
            for rail in RAILS:
                o, r, p = self.due(side, rail=rail, ad=ad)
                extra = ReviewHelpers.upload(self, self.m, r, order_proof(o + "private"))["id"]
                self.assertEqual(self.f.api("/c2c/reviews/" + r, self.m)["fastOffer"]["available"], True)
                self.assertIsNone(self.f.api("/c2c/reviews/" + r, self.peer)["fastOffer"])
                h = settle(self.f, self.m, o, p)
                row = self.read(self.peer, o)
                self.assertEqual(
                    (row["fastGuarantee"], row["destination"], row["events"][-1]["action"]),
                    (h, "seller" if side == "sell" else "buyer", h["action"]),
                )
                if p:
                    self.assertEqual(self.f.api("/c2c/reviews/" + r + "/evidence/" + p, self.peer)["id"], p)
                self.f.api("/c2c/reviews/" + r + "/evidence/" + extra, self.peer, want=(404, 422))
                self.f.api("/c2c/reviews/" + r + "/evidence/" + (p or extra), stranger, want=(404, 422))
                records.append(o)
        self.assertEqual(self.wallet(self.peer), 194)
        self.assertEqual(self.wallet(self.m), merchant_start - 50 + 12)
        self.assertEqual(self.me(self.m)["bond"]["fastHeld"], "12")
        self.f.api("/c2c/fast?scope=platform", self.support, want=(403, 422))
        self.assertEqual(self.f.api("/c2c/fast", stranger)["items"], [])
        path = "/c2c/fast?scope=platform&state=open&limit=3"
        first = self.f.api(path, self.admin)
        second = self.f.api(path + "&before=" + first["next"], self.admin)
        self.assertEqual([h["order"] for h in first["items"] + second["items"]], records[::-1])
        self.assertIsNone(second["next"])
        self.assertEqual(self.audit()["summary"]["fastGuaranteeDifferences"], 0)

    def test_competing_servers_cannot_overbook_eighty_percent_and_topup_requires_new_terms(self):
        ad = listing(self.f, self.m, "sell", "150")
        second_peer,_,_=self.user("other-fast-counterparty")
        orders = [self.due(amount=q, ad=ad,peer=t) for q,t in (("40",self.peer),("40",second_peer),("0.1",self.peer))]

        def prepare(row):
            o, _, p = row
            b = body_for(self.f, self.m, o, p)
            n = uuid.uuid4().hex
            return b, n, authorize(self.f, self.m, b, n)

        ready = list(map(prepare, orders))
        gate = Barrier(2)
        with second_service(self.f) as other, ThreadPoolExecutor(2) as pool:

            def post(i):
                b, n, v = ready[i]
                gate.wait(timeout=10)
                return (self.f, other)[i].api("/command", self.m, {**b, "verification": v}, n)

            self.assertEqual([x["fastGuarantee"]["quantity"] for x in pool.map(post, (0, 1))], ["40"] * 2)
        b, n, v = ready[2]
        self.f.api("/command", self.m, {**b, "verification": v}, n, want=422)
        self.assertEqual(self.me(self.m)["bond"]["fastHeld"], "80")
        self.assertEqual(self.read(self.peer, b["id"])["state"], "disputed")
        self.topup("0.00000001", wanted=422)
        funding = self.wallet(self.m)
        key = uuid.uuid4().hex
        posted = self.topup("12.5", nonce=key)
        self.assertEqual(self.topup("12.5", nonce=key), posted)
        self.assertEqual(posted["posted"], "112.5")
        self.assertEqual(self.wallet(self.m), funding - Decimal("12.5"))
        self.topup("12.5", wanted=422)
        self.f.api("/command", self.m, {**b, "verification": v}, n, want=422)
        self.assertEqual(settle(self.f, self.m, b["id"], None)["held"], "0.1")
        self.assertEqual(self.me(self.m)["bond"]["fastHeld"], "80.1")
        self.assertEqual(self.audit()["summary"]["fastGuaranteeDifferences"], 0)

    def test_order_supplement_rounds_up_to_six_places_and_needs_a_separate_settlement(self):
        o, r, p = self.due(amount="80.000001", ad=listing(self.f, self.m, "sell", "100"))
        path = "/c2c/orders/" + o + "/fast"
        offer = self.f.api(path, self.m)["offer"]
        q = offer["topup"]
        self.assertFalse(offer["available"])
        self.assertEqual(
            (q["quantity"], q["expectedPosted"], q["expectedRequired"], q["forOrder"]["review"]),
            ("0.000002", "100", "100", r),
        )
        self.assertEqual(self.read(self.peer, o)["state"], "disputed")
        before = self.wallet(self.m)
        self.f.api("/command", self.m, {**q, "quantity": "0.000001"}, uuid.uuid4().hex, want=422)
        self.f.api("/command", self.peer, q, uuid.uuid4().hex, want=422)
        nonce = uuid.uuid4().hex
        result = self.f.api("/command", self.m, q, nonce)
        self.assertEqual(self.f.api("/command", self.m, q, nonce), result)
        self.f.api("/command", self.m, q, uuid.uuid4().hex, want=422)
        self.assertEqual(
            (result["order"], result["posted"], self.wallet(self.m)),
            (o, "100.000002", before - Decimal(".000002")),
        )
        ready = self.f.api(path, self.m)["offer"]
        self.assertTrue(ready["available"])
        self.assertIsNone(ready["topup"])
        self.assertEqual(self.read(self.peer, o)["state"], "disputed")
        self.assertEqual(settle(self.f, self.m, o, p)["held"], "80.000001")
        self.assertEqual(self.audit()["summary"]["fastGuaranteeDifferences"], 0)

    def test_order_supplement_expires_when_the_other_party_replies(self):
        o, r, p = self.due(amount="90", ad=listing(self.f, self.m, "sell", "100"))
        path = "/c2c/orders/" + o + "/fast"
        q = self.f.api(path, self.m)["offer"]["topup"]
        self.assertEqual(q["quantity"], "12.5")
        before = self.wallet(self.m)
        self.f.cmd(self.peer, "p2p_message", order=o, body="我已付款，请核实到账")
        self.assertIsNone(self.f.api(path, self.m)["offer"]["topup"])
        self.f.api("/command", self.m, q, uuid.uuid4().hex, want=422)
        self.assertEqual((self.me(self.m)["bond"]["posted"], self.wallet(self.m)), ("100", before))

    def test_early_processed_and_responded_cases_remain_in_escrow(self):
        ad = listing(self.f, self.m, "sell", "80")
        o, r, p = open_appeal(self, self.m, self.peer, ad, "sell")
        b = body_for(self.f, self.m, o, p)
        n = uuid.uuid4().hex
        self.f.api("/c2c/fast/challenge", self.m, b, n, want=422)
        self.f.api("/c2c/orders/" + o + "/fast", self.peer, want=404)
        mature(self.f, r)
        proof = authorize(self.f, self.m, body_for(self.f, self.m, o, p), n)
        self.f.cmd(self.peer, "p2p_message", order=o, body="我已转账，请核对")
        self.f.api("/command", self.m, {**body_for(self.f, self.m, o, p), "verification": proof}, n, want=422)
        other, r, _ = self.due(ad=ad)
        self.f.cmd(self.support, "c2c_review_room", review=r, party="seller")
        self.assertFalse(self.f.api("/c2c/orders/" + other + "/fast", self.m)["offer"]["available"])
        third_party,_,_=self.user("incoming-fast-counterparty")
        incoming, r, _ = self.due(ad=ad,peer=third_party)
        row = self.read(self.m, incoming)
        self.f.cmd(
            self.m,
            "c2c_record_incoming",
            id=incoming,
            revision=0,
            channel="bank",
            amount="14",
            reference="private-incoming-123",
            received=row["created"],
            checked=True,
            checkedDifference=True,
            source="manual",
        )
        self.assertFalse(self.f.api("/c2c/orders/" + incoming + "/fast", self.m)["offer"]["available"])
        self.assertEqual(self.me(self.m)["bond"]["fastHeld"], "0")
        self.assertTrue(all(self.read(party,i)["state"] == "disputed" for party,i in ((self.peer,o),(self.peer,other),(third_party,incoming))))

    def test_payment_proof_consent_duplicates_and_wrong_verifications(self):
        ad = listing(self.f, self.m, "buy")
        o, r, p = self.due("buy", ad=ad)
        other, s, foreign = self.due("buy", ad=ad)
        b = body_for(self.f, self.m, o, p)
        for fields in ({"shareProof": False}, {"evidence": foreign}, {"confirmed": False}):
            self.f.api("/c2c/fast/challenge", self.m, {**b, **fields}, uuid.uuid4().hex, want=422)
        n = uuid.uuid4().hex
        proof = authorize(self.f, self.m, b, n)
        bad = {**proof, "code": "99999999" if proof["code"] != "99999999" else "00000000"}
        self.f.api("/command", self.m, {**b, "verification": bad}, n, want=422)
        self.f.api("/command", self.m, {**b, "verification": proof}, uuid.uuid4().hex, want=422)
        self.f.api("/command", self.m, {**b, "verification": proof}, n, device=uuid.uuid4().hex, want=401)
        self.assertEqual(self.read(self.peer, o)["state"], "disputed")
        result = self.f.api("/command", self.m, {**b, "verification": proof}, n)
        self.assertEqual(
            self.f.api("/c2c/operations/receipt", self.m, dict(action="fast_release", target=o), n)["item"],
            result,
        )
        duplicate = ReviewHelpers.upload(self, self.m, s, order_proof(o))["id"]
        self.f.api(
            "/c2c/fast/challenge",
            self.m,
            body_for(self.f, self.m, other, duplicate),
            uuid.uuid4().hex,
            want=422,
        )
        self.assertEqual(settle(self.f, self.m, other, foreign)["quantity"], "2")
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("UPDATE c2c_evidence SET jpeg=? WHERE seq=?", (b"changed-test-receipt", p))
        self.assertGreater(self.audit()["summary"]["fastGuaranteeDifferences"], 0)

    def test_partial_separate_compensation_preserves_other_liens(self):
        ad = listing(self.f, self.m, "sell", "150")
        o, r, p = self.due(amount="40", ad=ad)
        settle(self.f, self.m, o, p)
        other, s, p = self.due(amount="40", ad=ad)
        settle(self.f, self.m, other, p)
        third, t, p = self.due(amount="50", ad=ad)
        self.f.cmd(self.support, "c2c_review_room", review=t, party="buyer")
        self.f.cmd(
            self.support,
            "bond_propose",
            review=t,
            order=third,
            quantity="20.000001",
            disposition="resolve_release",
            reason="可用担保不足",
            want=422,
        )
        case = self.f.cmd(
            self.peer, "c2c_after_sale", id=o, issue="paid_after_cancel", reason="我已支付，请核对原单"
        )
        self.assertEqual(case["fastProtection"]["order"], o)
        self.assertEqual(self.read(self.peer, o)["fastGuarantee"]["state"], "review")
        self.f.cmd(self.support, "c2c_review_room", review=case["review"], party="buyer")
        claim = self.f.cmd(
            self.support,
            "bond_propose",
            review=case["review"],
            order=o,
            quantity="12",
            disposition="bond_only",
            reason="部分款项已经退回",
        )["id"]
        bal = self.wallet(self.peer)
        self.f.cmd(self.admin, "bond_review", id=claim, decision="approved", reason="独立审核付款与退款凭证")
        g = self.read(self.peer, o)["fastGuarantee"]
        self.assertEqual(
            (g["state"], g["held"], g["paid"], self.wallet(self.peer) - bal), ("held", "28", "12", 12)
        )
        self.assertEqual(
            (self.me(self.m)["bond"]["posted"], self.me(self.m)["bond"]["fastHeld"]), ("88", "68")
        )
        self.f.cmd(self.m, "merchant_exit", want=422)
        self.f.cmd(self.admin, "bond_review", id=claim, decision="approved", reason="重复审核", want=422)
        self.assertEqual(self.audit()["summary"]["fastGuaranteeDifferences"], 0)

    def test_counterparty_freeze_or_new_case_evidence_invalidates_a_grant(self):
        o, r, p = self.due("sell")
        b = body_for(self.f, self.m, o, p)
        n = uuid.uuid4().hex
        proof = authorize(self.f, self.m, b, n)
        self.f.cmd(
            self.admin, "user_control", target=self.pid, field="frozen", value=True, reason="测试订单核验"
        )
        self.f.api("/command", self.m, {**b, "verification": proof}, n, want=422)
        self.f.cmd(
            self.admin, "user_control", target=self.pid, field="frozen", value=False, reason="核验完成"
        )
        self.assertEqual(self.read(self.m, o)["state"], "disputed")
        second, s, _ = self.due("sell")
        body = body_for(self.f, self.m, second, None)
        key = uuid.uuid4().hex
        email = authorize(self.f, self.m, body, key)
        ReviewHelpers.upload(self, self.peer, s, order_proof(second + "buyer"))
        self.f.api("/command", self.m, {**body, "verification": email}, key, want=422)
        self.assertEqual(self.me(self.m)["bond"]["fastHeld"], "0")

    def test_report_at_cutoff_can_use_only_free_collateral_while_expiry_worker_is_pending(self):
        ad = listing(self.f, self.m, "sell", "100")
        o, r, p = self.due(amount="80", ad=ad)
        hold = settle(self.f, self.m, o, p)
        cutoff = hold["dueMs"]
        # Drive the production AFTER INSERT trigger at its exact boundary on one
        # connection to this temporary ledger. No application clock is changed.
        with closing(sqlite3.connect(self.f.db)) as db, db:
            boundary = math.nextafter(cutoff / 1000, math.inf)
            db.create_function("unixepoch", 1, lambda _: boundary)
            self.assertEqual(
                db.execute("SELECT CAST(unixepoch('subsec')*1000 AS INTEGER)").fetchone(), (cutoff,)
            )
            case = str(
                db.execute(
                    "INSERT INTO c2c_reviews(order_id,phase,origin_state,issue,opened_by,created) VALUES(?,'after_sale','cancelled','paid_after_cancel',?,?)",
                    (o, self.pid, cutoff // 1000),
                ).lastrowid
            )
            self.assertEqual(
                db.execute("SELECT COUNT(*) FROM c2c_fast_cases WHERE review=?", (case,)).fetchone(), (0,)
            )
        self.f.cmd(self.support, "c2c_review_room", review=case, party="buyer")
        fields = dict(order=o, review=case, disposition="bond_only", reason="核对普通售后可用担保")
        self.f.cmd(self.support, "bond_propose", quantity="20.000001", want=422, **fields)
        claim = self.f.cmd(self.support, "bond_propose", quantity="15", **fields)["id"]
        self.f.cmd(self.admin, "bond_review", id=claim, decision="approved", reason="普通保证金赔付")
        fast = self.read(self.peer, o)["fastGuarantee"]
        self.assertEqual((fast["paid"], fast["held"], fast["claim"]), ("0", "80", None))
        self.assertEqual(self.me(self.m)["bond"]["posted"], "85")
        self.assertEqual(self.audit()["summary"]["fastGuaranteeDifferences"], 0)


class SandboxFastLimit(ExpressCase):
    sandbox = True

    def test_sandbox_payment_already_received_cannot_be_cancelled_as_missing(self):
        m, _ = self.merchant("guarantee-sandbox")
        b, _, _ = self.user("sandbox-payer")
        self.f.cmd(b, "sandbox_fund")
        ad = listing(self.f, m, "sell")
        o = self.f.cmd(b, "p2p_order", ad=ad, quantity="2", channel="alipay")["id"]
        self.f.cmd(b, "sandbox_pay", id=o)
        r = self.f.cmd(m, "p2p_step", step="dispute", issue="payment_missing", reason="核对实际付款", id=o)[
            "review"
        ]
        mature(self.f, r)
        offer = self.f.api("/c2c/orders/" + o + "/fast", m)["offer"]
        self.assertFalse(offer["available"])
        self.assertIn("到账", offer["reason"])
        self.f.api("/c2c/fast/challenge", m, body_for(self.f, m, o, None), uuid.uuid4().hex, want=422)
        self.assertEqual(self.read(b, o)["state"], "disputed")
