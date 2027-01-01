"""Original-order refunds on disposable signed stores and a local mailbox."""

import re
import sqlite3
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier

import test_outbound as outbound
import test_wallet_pay as pay
from test_ledger_recovery import command
from test_platform import PlatformCase

BASE = pay.BASE + "/refund"


class Refunds(PlatformCase):
    setUpClass = classmethod(lambda cls: None)
    sql = pay.WalletPay.sql
    request = pay.WalletPay.request
    prepare = pay.WalletPay.prepare
    freeze = pay.WalletPay.freeze

    def setUp(self):
        pay.fees.TradingCommissions.setUp(self)
        self.a, self.aid, self.account = self.user("支付")
        self.b, self.bid, self.receiver = self.user("退回")
        self.credit(self.a, 25)

    def origin(self, n="3.4", asset="USDT"):
        q, k, p = self.prepare(n, asset)
        return self.f.api(pay.BASE + "/confirm", self.a, p, k)

    def preview(self, origin, n="1.2", who=None, want=200):
        return self.f.api(
            BASE + "/preview",
            who or self.b,
            dict(original=origin["id"], amount=n),
            want=want,
        )

    def proof(self, q):
        k = pay.op()
        r = self.f.api(BASE + "/challenge", self.b, q, k)
        self.assertEqual(r["terms"], q)
        self.assertEqual(r["delivery"], "local-mailbox")
        msg = (self.f.path / "mailbox" / (r["challenge"] + ".eml")).read_text()
        self.assertIn(q["original"], msg)
        self.assertIn(self.aid, msg)
        self.assertIn("本次退款 " + q["amount"] + " " + q["asset"], msg)
        return k, dict(
            terms=q, challenge=r["challenge"], code=re.search(r"验证码 (\d{8})", msg)[1]
        )

    def post(self, k, p, want=200):
        return self.f.api(BASE + "/confirm", self.b, p, k, want=want)

    def check(self, n):
        report = self.f.api("/staff/ledger/audit", self.admin)
        self.assertEqual(
            (report["walletPayments"], report["walletRefunds"], report["mismatches"]),
            (n + 1, n, 0),
            report,
        )
        self.f.cli("audit-wallets")
        self.f.cli("audit-support")

    def test_partial_complete_immutable_evidence_and_owner_scoping(self):
        f = self.f
        original = self.origin()
        selector = {"id": original["id"], "type": "wallet_pay"}
        ticket = f.cmd(self.a, "ticket", receipt=selector, body="核对原收款")["id"]
        page = pay.BASE + "?original=" + original["id"]
        preview = self.preview(original)
        self.assertEqual(
            (preview["available"], preview["remaining"], preview["sufficient"]),
            ("3.4", "2.2", True),
        )
        q = preview["terms"]
        k, p = self.proof(q)
        item = self.post(k, p)
        self.assertEqual(
            item["refund"],
            dict(
                original=original["id"],
                prior="0",
                cumulative="1.2",
                total="3.4",
                remaining="2.2",
            ),
        )
        self.assertEqual(
            (item["sender"], item["recipient"], item["fee"]), (self.bid, self.aid, "0")
        )
        self.assertEqual(f.api(BASE + "/challenge", self.b, q, k)["item"], item)
        self.assertEqual(self.wallet(self.a), Decimal("22.8"))
        self.assertEqual(self.wallet(self.b), Decimal("2.2"))
        self.preview(item, "0.1", self.a, 422)
        self.preview(original, "2.20000001", want=422)
        final = self.post(*self.proof(self.preview(original, "2.2")["terms"]))
        self.assertEqual(final["refund"]["remaining"], "0")
        self.preview(original, "0.00000001", want=422)
        self.assertEqual(self.wallet(self.b), 0)
        self.assertEqual(self.wallet(self.a), 25)
        outsider = self.user("旁观者")[0]
        self.assertEqual(f.api(page, outsider)["items"], [])
        self.assertEqual(f.api(pay.BASE, self.b)["pending"], [])
        for token in (self.b, self.a):
            data = f.api(page + "&limit=1", token)
            self.assertTrue(data["refundsEnabled"])
            self.assertEqual(data["items"][0]["id"], final["id"])
            self.assertEqual(
                f.api(page + "&before=" + data["next"], token)["items"][0]["id"],
                item["id"],
            )
            self.assertEqual(
                f.api(pay.BASE + "?id=" + original["id"], token)["items"][0][
                    "returned"
                ],
                "3.4",
            )
        f.api(page + "&id=" + item["id"], self.a, want=422)
        f.api("/staff" + page, self.agent, want=403)
        self.assertEqual(
            f.api("/staff" + page, self.admin)["items"][1]["refund"], item["refund"]
        )
        self.assertEqual(
            f.api("/tickets/" + ticket + "/messages", self.a)["caseReceipt"]["initial"],
            original,
        )
        self.assertEqual(
            f.api("/tickets/receipt", self.a, selector)["current"], original
        )
        selector["id"] = item["id"]
        f.api("/tickets/receipt", outsider, selector, want=422)
        tid = f.cmd(self.b, "ticket", receipt=selector, body="请核对退款")["id"]
        f.cmd(self.agent, "claim_ticket", id=tid)
        self.assertEqual(
            f.api("/tickets/" + tid + "/messages", self.agent)["caseReceipt"][
                "initial"
            ],
            item,
        )
        f.stop()
        f.start()
        self.assertEqual(self.post(k, {**p, "code": ""}), item)
        self.assertEqual(
            f.api(BASE + "/resolve", self.b, q, k),
            dict(owner=self.bid, item=item, closed=False),
        )
        self.check(2)

    def test_reject_forgery_wrong_account_amount_nonce_and_payment_challenge(self):
        f = self.f
        original = self.origin()
        for token in (self.a, self.user("第三人")[0]):
            self.preview(original, who=token, want=422)
        for amount in ["0", "-1", "1.00", "01", "3.40000001", "0.000000001", "1e0"]:
            self.preview(original, amount, want=422)
        q = self.preview(original)["terms"]
        k, p = self.proof(q)
        for change in [
            dict(amount="1"),
            dict(recipient=self.bid),
            dict(sender=self.aid),
            dict(asset="BTC"),
            dict(total="9"),
            dict(prior="0.1"),
            dict(original=pay.op()),
        ]:
            self.post(k, {**p, "terms": {**q, **change}}, 422)
        f.api(BASE + "/confirm", self.b, p, k, want=401, device="3" * 64)
        self.post(pay.op(), p, 422)
        request = f.cmd(self.a, "pay_request", asset="USDT", amount="1.2")
        f.api(pay.BASE + "/confirm", self.b, {**p, "terms": request}, k, want=422)
        n = pay.op()
        wrong = pay.authorization(f, self.b, request, n)
        self.post(n, {**wrong, "terms": q}, 422)
        self.post(k, p)
        self.post(k, {**p, "terms": {**q, "amount": "1"}}, 422)
        self.check(1)

    def test_two_processes_compete_for_same_partial_and_stale_prior(self):
        o = self.origin()
        both = [self.proof(self.preview(o, v)["terms"]) for v in ("1", "1.1")]
        with pay.second_service(self.f) as peer, ThreadPoolExecutor(4) as pool:
            start = Barrier(4)

            def run(args):
                server, (key, proof) = args
                start.wait(timeout=15)
                return server.api(
                    BASE + "/confirm", self.b, proof, key, want=(200, 422)
                )

            results = list(
                pool.map(run, [(s, t) for t in both for s in (peer, self.f)])
            )
        ok = [r for r in results if r.get("id")]
        self.assertEqual(len(ok), 2)
        self.assertEqual(ok[0], ok[1])
        self.assertEqual(self.wallet(self.b), Decimal(ok[0]["refund"]["remaining"]))
        self.check(1)

    def test_resolution_serializes_with_confirmation_and_rejects_late_retry(self):
        f = self.f
        o = self.origin()
        q = self.preview(o)["terms"]
        k, p = self.proof(q)

        def close():
            return f.api(BASE + "/resolve", self.b, q, k)

        self.assertTrue(close()["closed"])
        f.stop()
        f.start()
        self.assertIsNone(close()["item"])
        f.api(BASE + "/challenge", self.b, q, k, want=422)
        f.api(BASE + "/resolve", self.b, {**q, "amount": "1"}, k, want=422)
        self.post(k, p, 422)
        k, p = self.proof(q)
        with pay.second_service(f) as peer, ThreadPoolExecutor(2) as pool:
            start = Barrier(2)

            def race(action):
                start.wait(timeout=15)
                return action()

            sent = pool.submit(
                race, lambda: peer.api(BASE + "/confirm", self.b, p, k, want=(200, 422))
            )
            status = pool.submit(race, close).result()
            r = sent.result()
        self.assertEqual(close(), status)
        self.assertEqual(status["closed"], "id" not in r)
        if status["closed"]:
            self.post(k, p, 422)
        else:
            self.assertEqual(self.post(k, p), status["item"])
        self.check(int(not status["closed"]))

    def test_factor_and_failure_after_debit_roll_back_code_and_every_leg(self):
        f = self.f
        cfg = pay.setup(f, self.b, self.receiver)
        pay.enable(f, self.b, cfg)
        q = self.preview(self.origin())["terms"]
        k, p = self.proof(q)
        self.assertTrue(
            f.api(BASE + "/challenge", self.b, q, k)["authenticatorRequired"]
        )
        self.post(k, p, 428)
        p["authenticatorCode"] = pay.otp(cfg["setupKey"])
        self.sql(
            "CREATE TRIGGER refund_failure BEFORE INSERT ON pay_refunds BEGIN SELECT RAISE(ABORT,'simulate refund failure'); END"
        )
        self.post(k, p, 500)
        self.assertEqual(self.wallet(self.b), Decimal("3.4"))
        self.assertEqual(self.wallet(self.a), Decimal("21.6"))
        self.assertEqual(
            self.sql(
                "SELECT status FROM email_challenges WHERE id=?", (p["challenge"],)
            ),
            [("ready",)],
        )
        self.assertEqual(self.sql("SELECT count(*) FROM pay_requests"), [(1,)])
        self.sql("DROP TRIGGER refund_failure")
        self.post(k, p)
        self.assertTrue(
            f.api("/staff" + pay.BASE, self.admin)["items"][0]["authenticator"]
        )
        self.check(1)

    def test_freeze_balance_outbound_limit_and_whitelist_rechecked(self):
        f = self.f
        o = self.origin()
        q = self.preview(o)["terms"]
        k, p = self.proof(q)
        self.freeze(self.aid)
        self.post(k, p, 422)
        self.freeze(self.aid, False)
        self.move(self.b, "spot", 3)
        self.assertFalse(self.preview(o)["sufficient"])
        self.post(k, p, 422)
        self.move(self.b, "funding", 3, source="spot")
        outbound.apply(f, self.b, "1")
        self.post(k, p, 422)
        self.post(*self.proof(self.preview(o, "1")["terms"]))
        self.assertEqual(outbound.summary(f, self.b)["remaining"], "0")
        pay.change(f, self.b, pay.settings(0, True, 24))
        self.assertTrue(self.preview(o)["whitelist"])
        f.api(
            BASE + "/challenge",
            self.b,
            self.preview(o, "0.1")["terms"],
            pay.op(),
            want=422,
        )
        self.check(1)

    def test_native_smallest_unit_and_revoked_session(self):
        self.credit(self.a, 1, native=True)
        o = self.origin("0.00000001", "ETH")
        q = self.preview(o, "0.00000001")["terms"]
        k, p = self.proof(q)
        login = self.f.api("/login", data=self.receiver)["token"]
        self.post(k, p, 401)
        self.b = login
        self.post(k, p, 422)
        self.post(*self.proof(q))
        self.assertEqual(self.wallet(self.a, asset="ETH"), 1)
        self.assertEqual(self.wallet(self.b, asset="ETH"), 0)
        self.check(1)

    def test_audit_rejects_missing_or_rewritten_refund_proof_without_balance_change(
        self,
    ):
        f = self.f
        o = self.origin()
        q = self.preview(o)["terms"]
        f.api(BASE + "/resolve", self.b, q, pay.op())
        self.post(*self.proof(q))
        self.check(1)
        for query in [
            "DELETE FROM pay_refunds",
            "UPDATE pay_refund_closed SET nonce='new'",
        ]:
            with self.assertRaises(sqlite3.IntegrityError):
                self.sql(query)
        for i, query in enumerate(
            [
                "DROP TABLE pay_refunds;DROP TABLE pay_refund_closed;",
                "DROP TRIGGER pr_guard;",
                "UPDATE pay_refunds SET cumulative=cumulative+1;",
                "DELETE FROM pay_refunds;",
                "UPDATE pay_refund_closed SET nonce='other';",
            ]
        ):
            file = f.path / f"altered{i}.sqlite3"
            with (
                closing(sqlite3.connect(f.db)) as source,
                closing(sqlite3.connect(file)) as copy,
            ):
                source.backup(copy)
                if i >= 2:
                    guard = ["pr_0_update", "pr_0_delete", "pr_1_update"][i - 2]
                    definition = copy.execute(
                        "SELECT sql FROM sqlite_schema WHERE name=?", (guard,)
                    ).fetchone()[0]
                    query = f"DROP TRIGGER {guard};{query}{definition};"
                copy.executescript(query)
            command(f, "audit-wallets", db=file, ok=False)


class RefundCoins(PlatformCase):
    sandbox = True
    prepare = Refunds.prepare
    request = Refunds.request
    preview = Refunds.preview
    origin = Refunds.origin
    proof = Refunds.proof
    post = Refunds.post

    def test_five_funding_currencies_exact_returns_never_touch_platform_token(self):
        f = self.f
        self.a, self.aid, _ = self.user("五币付款方")
        self.b, self.bid, _ = self.user("五币退款方")
        f.cmd(self.a, "sandbox_trade_assets")
        f.cmd(self.a, "sandbox_fund")
        for asset, amount in [
            ("BTC", "0.01"),
            ("ETH", "0.5"),
            ("BNB", "2"),
            ("SOL", "10"),
            ("USDT", "1000"),
        ]:
            before = self.wallet(self.a, asset=asset)
            original = self.origin(amount, asset)
            self.assertEqual(self.wallet(self.a, asset=asset), 0)
            terms = self.preview(original, amount)["terms"]
            r = self.post(*self.proof(terms))
            self.assertEqual(r["asset"], asset)
            self.assertEqual(r["refund"]["remaining"], "0")
            self.assertEqual(self.wallet(self.a, asset=asset), before)
            self.assertEqual(self.wallet(self.b, asset=asset), 0)
        f.cmd(self.b, "pay_request", amount="1", asset="XLAN", want=422)
        report = f.api("/staff/ledger/audit", self.admin)
        self.assertEqual(
            (report["walletPayments"], report["walletRefunds"], report["mismatches"]),
            (10, 5, 0),
        )
