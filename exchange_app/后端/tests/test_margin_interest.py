"""Isolated interest history and wallet settlement from the signed quote."""

import uuid
from copy import deepcopy
from decimal import Decimal as D
from urllib.parse import urlencode

from interest_time import shift_loan
from test_wallet_repay import BASE, BorrowerCase, body, select

SCALE = 100000000
YEAR = 365 * 86400 * 100


class Interest(BorrowerCase):
    def test_unsupported_drop_in_unpaid_interest_fails_reconciliation(self):
        self.setup_loan()
        self.age()
        event = self.borrow(amount="1")
        self.f.cmd(self.a, "repay", symbol="ETH", asset="USDT", repayAll=True)
        self.assertEqual(
            self.f.api("/margin/reconciliation", self.admin)["mismatches"], 0
        )
        self.sql(
            "UPDATE margin_loan_events SET interest_after=interest_after+100000000 WHERE reference=?",
            (event["id"],),
        )
        audit = self.f.api("/margin/reconciliation", self.admin)
        self.assertIn("interest_balance", {e["check"] for e in audit["issues"]})
        self.page(want=422)

    def page(self, symbol="ETH", asset="USDT", token=None, want=200, **q):
        return self.f.api(
            "/margin/interest?" + urlencode(dict(symbol=symbol, asset=asset, **q)),
            token or self.a,
            want=want,
        )

    def age(self, s="ETH", a="USDT", secs=86400):
        shift_loan(self.f, self.uid, secs, s, a)
        return self.sql(
            "SELECT principal,interest,carry,updated FROM loans WHERE uid=? AND symbol=? AND asset=?",
            (self.uid, s, a),
        )[0]

    def test_unposted_interest_carry_and_partial_repayments_on_page_boundary(self):
        self.setup_loan()
        p, d, c, t = self.age()
        page = self.page()
        x = page["summary"]
        self.assertEqual(x["count"], 1)
        n = p * 6 * (x["asOf"] - t) + c
        self.assertEqual(D(x["pending"]) * SCALE, n // YEAR)
        self.assertEqual(D(x["next24h"]) * SCALE, (n % YEAR + p * 6 * 86400) // YEAR)
        self.assertEqual((x["booked"], x["due"]), ("0", x["pending"]))
        self.assertEqual(self.age(secs=0), (p, d, c, t))
        self.f.cmd(self.a, "repay", symbol="ETH", asset="USDT", quantity="0.001")
        self.age()
        self.borrow(amount="2")
        self.age()
        r = self.post(self.plan([select(amount="interest")], ["funding"]))
        line = r["items"][0]
        self.assertEqual(
            (
                line["target"],
                line["principalAfter"],
                line["principal"],
                line["interestAfter"],
            ),
            ("interest", "82", "0", "0"),
        )
        self.assertEqual(
            self.sql(
                "SELECT SUM(open_principal) FROM margin_loan_events WHERE uid=?",
                (self.uid,),
            )[0][0],
            82 * SCALE,
        )
        all_rows = self.page()["items"]
        cursor = None
        for i in range(4):
            resp = self.page(limit=1, **({"before": cursor} if i else {}))
            self.assertEqual(resp["items"], [all_rows[i]])
            cursor = resp["next"]
        self.assertIsNone(cursor)
        self.assertEqual(all_rows[0]["batch"], r["id"])
        self.assertEqual(all_rows[0]["movement"], line["movement"])
        self.assertEqual(all_rows[1]["before"], all_rows[2]["after"])
        self.assertGreater(D(all_rows[1]["accrued"]), 0)
        self.assertEqual(all_rows[2]["paid"], "0.001")
        self.assertEqual(all_rows[3]["accrued"], "0")
        self.assertEqual(
            sum(D(z["accrued"]) for z in all_rows), D(resp["summary"]["booked"])
        )
        self.assertEqual(D(resp["summary"]["paid"]), D(line["paid"]) + D("0.001"))
        self.post(self.plan())
        closed = self.page()["summary"]
        self.assertEqual(closed["accrued"], closed["paid"])
        self.assertEqual(
            [closed[k] for k in ["due", "principal", "next24h"]], ["0"] * 3
        )
        self.audit(2, 2)

    def test_mixed_targets_shared_balance_and_duplicate_resolution(self):
        for s in ["ETH", "BTC", "SOL"]:
            self.setup_loan(s)
            self.age(s)
        self.move(self.a, "spot", "0.02")
        q = self.plan(
            [select(amount="interest"), select("BTC", amount="1"), select("SOL")]
        )
        a = q["terms"]["rows"][0]
        self.assertEqual([a["amount"], a["limit"]], [a["interest"], a["interestCap"]])
        bad = deepcopy(q)
        bad["terms"]["spec"]["items"][0]["amount"] = "all"
        self.post(bad, want=422)
        nonce = uuid.uuid4().hex
        r = self.post(q, nonce)
        self.assertEqual(self.post(q, nonce), r)
        self.assertEqual(
            self.f.api(BASE + "/resolve", self.a, body(q), nonce)["status"], "posted"
        )
        self.assertEqual(r["cleared"], 1)
        self.assertEqual([i["target"] for i in r["items"]], ["interest", "1", "all"])
        self.assertEqual(self.page()["summary"]["principal"], "80")
        self.assertEqual(self.page("SOL")["summary"]["principal"], "0")
        self.assertEqual(D(r["items"][0]["paid"]), D(self.page()["summary"]["paid"]))
        self.assertEqual(self.wallet(self.a, "spot"), 0)
        self.audit(1, 3)

    def test_original_coin_zero_dust_and_no_escalation_when_loan_changes(self):
        self.move(self.a, "margin:ETH", 120)
        self.f.cmd(self.admin, "sandbox_trade_assets")
        self.f.cmd(self.admin, "fund_pool", asset="ETH", quantity="0.0001")
        self.borrow("ETH", "ETH", "0.0001")
        choice = [select("ETH", "ETH", "interest")]
        self.plan(choice, ["margin"], want=422)
        self.age(a="ETH", secs=365 * 86400)
        self.assertEqual(self.page(asset="ETH")["summary"]["due"], "0.000006")
        self.assertEqual(self.page()["items"], [])
        q = self.plan(choice, ["funding"])
        self.assertIsNone(q["stamp"])
        q = self.plan(choice, ["margin"])
        self.f.cmd(self.a, "repay", symbol="ETH", asset="ETH", quantity="0.000001")
        self.post(q, want=422)
        x = self.plan(choice, ["margin"])
        self.post(x, who=self.b, want=422)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="还款签名冻结测试",
        )
        self.post(x, want=403)
        self.assertEqual(self.page(asset="ETH")["summary"]["paid"], "0.000001")
        self.audit(0, 0)

    def test_scope_anchor_ticket_pins_single_event_without_current_balance(self):
        self.setup_loan()
        self.age()
        r = self.post(self.plan([select(amount="interest")]))
        ref = dict(type="margin_interest", id=r["items"][0]["repayment"])
        one = self.page(reference=ref["id"])
        self.assertEqual(len(one["items"]), 1)
        self.assertEqual(self.page(token=self.b, reference=ref["id"])["items"], [])
        for args in [
            dict(uid=self.uid),
            dict(limit=0),
            dict(before=-1),
            dict(asset="BTC"),
            dict(before=one["items"][0]["seq"], symbol="BTC"),
            dict(limit=51),
            dict(scope="platform", uid=self.uid, token=self.a),
        ]:
            self.page(want=403 if args.get("scope") else 422, **args)
        self.page(token=self.agent, scope="platform", uid=self.uid, want=403)
        staff = self.page(
            token=self.admin, scope="platform", uid=self.uid, reference=ref["id"]
        )
        self.assertEqual(staff["items"], one["items"])
        self.f.cmd(self.b, "ticket", receipt=ref, body="别人的凭证", want=422)
        key = self.f.cmd(self.a, "ticket", receipt=ref, body="利息核对")["id"]
        self.f.cmd(self.agent, "claim_ticket", id=key)
        self.post(self.plan())
        proof = self.f.api("/tickets/" + key + "/messages", self.agent)["caseReceipt"]
        self.assertEqual(proof["current"], one["items"][0])
        self.assertFalse(
            {"owner", "parts", "summary", "free", "pending", "carry"}
            & proof["current"].keys()
        )
        self.assertEqual(
            [
                x["key"]
                for x in self.f.api(
                    "/tickets/records?type=margin_interest&reference=" + ref["id"],
                    self.a,
                )["items"]
            ],
            [ref],
        )
        self.audit(2, 2)
