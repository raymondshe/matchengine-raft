"""Atomic multi-account repayments, signed requests and independent ledger checks."""

import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from decimal import Decimal as D
from urllib.parse import urlencode

from fixture import Instance
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_platform import PlatformCase

BASE = "/margin/repayments"
DEBTS = {"BTC": "0.0005", "ETH": "0.01", "BNB": "0.05", "SOL": "0.3"}


def select(symbol="ETH", asset="USDT", amount="all"):
    return dict(symbol=symbol, asset=asset, amount=amount)


def body(q):
    return dict(kind="wallet_repay", terms=q["terms"], stamp=q["stamp"])


class BorrowerCase(PlatformCase):
    sandbox = True
    setUpClass = classmethod(lambda cls: None)

    def setUp(self):
        f = self.f = Instance(sandbox=True).__enter__()
        self.addCleanup(f.__exit__, None, None, None)
        self.admin = f.api("/login", data=f.staff["平台管理员"])["token"]
        self.agent = f.api("/login", data=f.staff["客服坐席"])["token"]
        self.a, self.uid, self.credentials = self.user("borrower")
        self.b, self.other, _ = self.user("second-owner")
        f.cmd(self.admin, "sandbox_admin_fund")
        f.cmd(self.a, "sandbox_fund")
        f.cmd(self.admin, "fund_pool", asset="USDT", quantity="900")
        self.wait_for(
            lambda: all(
                (f.api("/market?venue=spot&symbol=" + s)["mark"] or {}).get("fresh")
                for s in DEBTS
            )
        )

    def sql(self, s, args=()):
        with closing(sqlite3.connect(self.f.db)) as db, db:
            return db.execute(s, args).fetchall()

    def borrow(self, s="ETH", coin="USDT", amount="80"):
        return self.f.cmd(self.a, "borrow", symbol=s, asset=coin, quantity=amount)

    def setup_loan(self, s="ETH"):
        self.move(self.a, "margin:" + s, 120)
        self.borrow(s)

    def plan(self, items=None, sources=None, want=200, who=None):
        return self.f.api(
            BASE + "/preview",
            who or self.a,
            dict(
                sources=sources if sources is not None else ["spot", "funding"],
                items=[select()] if items is None else items,
            ),
            want=want,
        )

    def post(self, q, nonce=None, who=None, want=200, server=None):
        return (server or self.f).api(
            "/command", who or self.a, body(q), nonce or uuid.uuid4().hex, want=want
        )

    def history(self, who=None, want=200, **args):
        return self.f.api(BASE + "?" + urlencode(args), who or self.a, want=want)

    def audit(self, n, k):
        d = self.f.api("/staff/ledger/audit", self.admin)
        self.assertEqual(
            (d["repayBatches"], d["repayLines"], d["mismatches"]),
            (n, k, 0),
            d["issues"],
        )
        for name in [
            "audit-wallets",
            "audit-isolated-margin",
            "audit-trade-fees",
            "audit-spot-settlements",
            "audit-support",
        ]:
            self.f.cli(name)


class Repayments(BorrowerCase):
    def test_four_pairs_eight_loans_existing_order_and_shared_free_limit(self):
        f = self.f
        for who in (self.a, self.admin):
            f.cmd(who, "sandbox_trade_assets")
        selected = []
        for s, n in DEBTS.items():
            self.setup_loan(s)
            f.cmd(self.admin, "fund_pool", asset=s, quantity=n)
            self.borrow(s, s, n)
            selected.extend([select(s), select(s, s)])
        self.move(self.a, "spot", 135)
        order = self.order(self.a, "buy", ".01", "2000")["id"]
        self.assertEqual(self.wallet(self.a, "spot", "USDT", "held"), 20)
        q = self.plan(selected)
        self.assertTrue(q["terms"]["covered"])
        d = q["terms"]["rows"]
        self.assertEqual(
            sum(D(x["draws"][0]["limit"]) for x in d if x["asset"] == "USDT"), 115
        )
        self.assertTrue(all(x["shortfall"] == "0" for x in d))
        before = {s: self.wallet(self.a, asset=s) for s in [*DEBTS, "USDT"]}
        time.sleep(1.1)
        r = self.post(q)
        self.assertEqual((r["cleared"], len(r["items"])), (8, 8))
        self.assertEqual(self.wallet(self.a, "spot"), 0)
        self.assertEqual(self.wallet(self.a, "spot", "USDT", "held"), 20)
        for p in r["items"]:
            self.assertEqual(D(p["paid"]), D(p["principal"]) + D(p["interest"]))
            self.assertEqual(D(p["paid"]), sum(D(x["amount"]) for x in p["parts"]))
            self.assertTrue(all(D(x["amount"]) <= D(x["limit"]) for x in p["parts"]))
            self.assertEqual(self.history(reference=p["repayment"])["items"], [r])
            self.assertEqual(
                self.wallet(self.a, "margin:" + p["symbol"], p["asset"]),
                200 if p["asset"] == "USDT" else D(DEBTS[p["asset"]]),
            )
        for coin, initial in before.items():
            amount = sum(
                D(p["parts"][1]["amount"]) for p in r["items"] if p["asset"] == coin
            )
            self.assertEqual(initial - self.wallet(self.a, asset=coin), amount)
        self.assertEqual(
            self.history(
                self.admin, scope="platform", uid=self.uid, symbol="ETH", asset="BTC"
            )["items"],
            [],
        )
        self.assertEqual(
            self.history(
                self.admin, scope="platform", uid=self.uid, symbol="BTC", asset="BTC"
            )["items"],
            [r],
        )
        f.cmd(self.a, "cancel_order", id=order)
        self.assertEqual(self.wallet(self.a, "spot"), 20)
        self.audit(1, 8)

    def test_priority_covers_current_loans_before_interest_buffer_and_partial(self):
        self.setup_loan()
        self.setup_loan("SOL")
        self.move(self.a, "spot", 100)
        q = self.plan([select(), select("SOL", amount="20")])
        self.assertEqual(q["terms"]["rows"][1]["draws"][0]["amount"], "20")
        self.assertEqual(q["terms"]["rows"][0]["draws"][0]["limit"], "80")
        self.assertGreater(D(q["terms"]["rows"][0]["draws"][1]["limit"]), 0)
        time.sleep(1.1)
        r = self.post(q)
        self.assertEqual(r["cleared"], 1)
        x = r["items"][1]
        self.assertEqual(x["paid"], "20")
        self.assertGreater(D(x["interest"]), 0)
        self.assertEqual(D(x["principalAfter"]), 80 - D(x["principal"]))
        self.assertEqual(self.wallet(self.a, "spot"), 0)
        q = self.plan([select("SOL")], ["margin"])
        r = self.post(q)
        self.assertEqual(r["cleared"], 1)
        self.assertIsNone(r["items"][0]["parts"][0]["debit"])
        self.assertEqual(
            self.wallet(self.a, "margin:SOL"), 200 - D(r["items"][0]["paid"])
        )
        self.audit(2, 3)

    def test_shortfall_held_and_ineligible_sources(self):
        self.setup_loan()
        self.move(self.a, "spot", 80)
        self.order(self.a, "buy", ".02", "2000")
        q = self.plan(sources=["spot"])
        self.assertIsNone(q["stamp"])
        self.assertFalse(q["terms"]["covered"])
        self.assertGreater(D(q["terms"]["rows"][0]["shortfall"]), 40)
        self.post(q, want=422)
        for sources in ([], ["margin:ETH"], ["futures"], ["spot", "spot"], ["other"]):
            self.plan(sources=sources, want=422)
        for bad in (
            [],
            [select(), select()],
            [select(asset="BTC")],
            [select(amount="10.000000001")],
            [select(amount="0")],
            [select(amount="85")],
            [select(amount="1e2")],
            [select("ETH", "XLAN")],
            [select()] * 9,
        ):
            self.plan(bad, want=422)
        self.plan(who=self.admin, want=422)
        self.history(self.b, scope="platform", want=403)
        self.history(self.agent, scope="platform", want=403)
        self.history(uid=self.uid, want=422)
        self.history(limit=21, want=422)
        self.history(before=0, want=422)
        self.audit(0, 0)

    # Two independent writers, one customer idempotency key.
    def test_concurrent_retry_recovery_and_fenced_late_submit(self):
        self.setup_loan()
        q = self.plan([select(amount="2")], ["funding"])
        nonce = uuid.uuid4().hex
        with second_service(self.f) as other, ThreadPoolExecutor(6) as pool:
            results = list(
                pool.map(
                    lambda i: self.post(q, nonce, server=(other if i % 2 else self.f)),
                    range(6),
                )
            )
        self.assertTrue(all(r == results[0] for r in results))
        self.assertEqual(self.wallet(self.a), 878)
        self.post(q, want=422)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.post(q, nonce), results[0])
        self.assertEqual(
            self.f.api(BASE + "/resolve", self.a, body(q), nonce)["item"], results[0]
        )
        nextq = self.plan()
        self.post(nextq, nonce, want=422)
        nonce = uuid.uuid4().hex
        for _ in range(2):
            self.assertEqual(
                self.f.api(BASE + "/resolve", self.a, body(nextq), nonce)["status"],
                "abandoned",
            )
        self.post(nextq, nonce, want=409)
        self.assertEqual(self.history()["items"], [results[0]])
        self.audit(1, 1)

    def test_tamper_freeze_stale_balance_or_debt_and_wrong_account(self):
        self.setup_loan()
        q = self.plan()
        self.post(q, who=self.b, want=422)
        self.f.api(BASE + "/resolve", self.b, body(q), uuid.uuid4().hex, want=422)
        for k, v in [
            ("expiresMs", q["terms"]["expiresMs"] + 1000),
            ("owner", self.other),
            ("revision", "invalid"),
        ]:
            changed = deepcopy(q)
            changed["terms"][k] = v
            self.post(changed, want=422)
        tamper = deepcopy(q)
        tamper["terms"]["spec"]["sources"].reverse()
        self.post(tamper, want=422)
        self.move(self.a, "spot", 85)
        self.post(q, want=422)
        q = self.plan()
        self.borrow(amount="1")
        self.post(q, want=422)
        q = self.plan()
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="审核中的账户",
        )
        self.post(q, want=403)
        self.plan(want=403)
        self.assertEqual(self.wallet(self.a, "spot"), 85)
        self.audit(0, 0)

    def test_rollback_on_second_payment_same_nonce_resubmits_whole_batch(self):
        self.setup_loan()
        self.setup_loan("BNB")
        q = self.plan([select(), select("BNB")])
        nonce = uuid.uuid4().hex
        wallets = self.me(self.a)["wallets"]
        self.sql("""CREATE TRIGGER fail_midway BEFORE INSERT ON margin_repay_lines WHEN NEW.ordinal=1
          BEGIN SELECT RAISE(ABORT,'rollback second repayment');END""")
        self.post(q, nonce, want=500)
        self.assertEqual(self.me(self.a)["wallets"], wallets)
        self.assertEqual(self.history()["items"], [])
        self.assertEqual(
            self.sql(
                "SELECT count(*) FROM margin_loan_events WHERE source='wallet_repay'"
            ),
            [(0,)],
        )
        self.sql("DROP TRIGGER fail_midway")
        self.assertEqual(self.post(q, nonce)["cleared"], 2)
        self.audit(1, 2)

    def test_durable_receipts_paging_support_redaction_and_repayment_link(self):
        self.setup_loan()
        receipts = [self.post(self.plan([select(amount="1")])) for _ in range(4)]
        top = self.history(limit=2)
        self.assertEqual(top["items"], receipts[:1:-1])
        page = self.history(limit=2, before=top["next"])
        self.assertEqual(page["items"], receipts[1::-1])
        self.assertIsNone(page["next"])
        r = receipts[-1]
        self.assertEqual(
            self.f.api("/margin/history?symbol=ETH", self.a)["items"][0]["repayment"],
            r["id"],
        )
        self.assertEqual(self.history(self.b, reference=r["id"])["items"], [])
        ref = dict(type="wallet_repay", id=r["id"])
        self.f.cmd(self.b, "ticket", receipt=ref, body="请求他人还款", want=422)
        key = self.f.cmd(self.a, "ticket", receipt=ref, body="核对还款")["id"]
        self.f.cmd(self.agent, "claim_ticket", id=key)
        proof = self.f.api("/tickets/" + key + "/messages", self.agent)["caseReceipt"][
            "current"
        ]
        self.assertEqual(proof["items"][0]["paid"], "1")
        self.assertFalse({"owner", "sources", "revision", "nonce"} & proof.keys())
        self.assertFalse(
            {"parts", "principalAfter", "free", "limit"} & proof["items"][0].keys()
        )
        self.assertIn(
            ref,
            [
                x["key"]
                for x in self.f.api("/tickets/records?type=wallet_repay", self.a)[
                    "items"
                ]
            ],
        )
        self.audit(4, 4)

    def test_exact_debit_after_many_newer_wallet_movements(self):
        self.setup_loan()
        receipt = self.post(self.plan(sources=["funding"]))
        item = receipt["items"][0]
        seq = item["parts"][0]["debit"]
        for _ in range(21):
            self.move(self.a, "spot", 1)
            self.move(self.a, "funding", 1, source="spot")
        path = "/wallets/history?wallet=funding&asset=USDT"
        latest = self.f.api(path + "&limit=40", self.a)["items"]
        self.assertEqual(len(latest), 40)
        self.assertTrue(all(int(x["seq"]) > int(seq) for x in latest))
        anchored = path + f"&before={int(seq) + 1}&limit=1"
        page = self.f.api(anchored, self.a)
        self.assertEqual(page["owner"], self.uid)
        (debit,) = page["items"]
        self.assertEqual(debit["seq"], seq)
        self.assertEqual(debit["repayment_batch"], receipt["id"])
        self.assertEqual(D(debit["free_delta"]), -D(item["paid"]))
        self.assertTrue(
            all(x["seq"] != seq for x in self.f.api(anchored, self.b)["items"])
        )
        self.audit(1, 1)

    def test_independent_replay_detects_corrupt_transfer_and_orphans(self):
        self.setup_loan()
        self.post(self.plan())
        self.audit(1, 1)
        for i, stmt in enumerate(
            [
                "UPDATE margin_repay_batches SET basis=json_set(basis,'$.debts[0].loan.carry',55)",
                "UPDATE margin_repay_batches SET receipt=json_set(receipt,'$.items[0].paid','1')",
                "DELETE FROM margin_repay_lines",
                "UPDATE margin_loan_events SET source='manual' WHERE source='wallet_repay'",
                "UPDATE movements SET ref='wrong' WHERE reason='多账户还款划出'",
                "DELETE FROM audit WHERE action='wallet_repay'",
                "UPDATE commands SET fingerprint='wrong' WHERE nonce IN(SELECT nonce FROM margin_repay_batches)",
                "DROP TABLE margin_repay_lines",
            ]
        ):
            path = self.f.path / ("damage-" + str(i) + ".sqlite3")
            with (
                closing(sqlite3.connect(self.f.db)) as src,
                closing(sqlite3.connect(path)) as db,
                db,
            ):
                src.backup(db)
                db.execute("DROP TRIGGER mr_batch_fixed")
                db.execute("DROP TRIGGER mr_line_keep")
                db.execute(stmt)
            command(self.f, "audit-wallets", db=path, ok=False)

    # Account and time boundaries use the actual device handshake and wall clock.
    def test_switched_device_may_read_but_cannot_commit_previous_quote(self):
        from test_email_security import new_device

        self.setup_loan()
        first = self.post(self.plan([select(amount="1")]))
        old = self.plan()
        device = new_device()
        f = self.f
        token = f.api(
            "/login",
            data={
                **self.credentials,
                **f.email_proof("device", self.credentials, device),
            },
            device=device,
        )["token"]
        self.post(old, want=401)
        f.api("/command", token, body(old), uuid.uuid4().hex, device=device, want=422)
        self.assertEqual(f.api(BASE, token, device=device)["items"], [first])
        self.audit(1, 1)

    def test_cooling_permits_repayment_and_expired_plan_never_debits(self):
        from test_trade_cooling import body as cooling

        self.setup_loan()
        f = self.f
        stop = f.api("/trading/cooling/preview", self.a, dict(market="margin", days=7))
        f.api("/command", self.a, cooling(stop), uuid.uuid4().hex)
        f.cmd(self.a, "borrow", symbol="ETH", asset="USDT", quantity="2", want=403)
        old = self.plan()
        amount = self.wallet(self.a)
        time.sleep(max(0, old["terms"]["expiresMs"] / 1000 - time.time() + 0.12))
        self.post(old, want=422)
        self.assertEqual(self.wallet(self.a), amount)
        result = self.post(self.plan())
        self.assertEqual(result["cleared"], 1)
        self.assertEqual(self.wallet(self.a), amount - D(result["items"][0]["paid"]))
        self.audit(1, 1)
