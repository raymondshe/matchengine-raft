"""Move multiple currencies across owned wallets via the real signed command pipeline."""

import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from decimal import Decimal as D
from urllib.parse import urlencode

from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_wallet_repay import BorrowerCase

BASE = "/wallets/transfers"


def leg(to="spot", amount="12", asset="USDT", source="funding"):
    return {"from": source, "to": to, "asset": asset, "amount": amount}


def intent(q):
    return {"kind": "transfer_batch", "stamp": q["stamp"], "terms": q["terms"]}


def key(q):
    return "bt-" + q["terms"]["id"]


class Batches(BorrowerCase):
    def setUp(self):
        super().setUp()
        self.f.cmd(self.a, "sandbox_trade_assets")

    def plan(self, items=None, want=200, who=None):
        return self.f.api(
            BASE + "/preview",
            who or self.a,
            {"items": items if items is not None else [leg(), leg("futures", "20")]},
            want=want,
        )

    def send(self, q, want=200, nonce=None, who=None, server=None):
        return (server or self.f).api(
            "/command", who or self.a, intent(q), nonce or key(q), want=want
        )

    def resolve(self, q, want=200, who=None, server=None):
        return (server or self.f).api(
            BASE + "/resolve",
            who or self.a,
            {"owner": self.uid, "id": q["terms"]["id"]},
            key(q),
            want=want,
        )

    def history(self, who=None, want=200, **kw):
        return self.f.api(BASE + "?" + urlencode(kw), who or self.a, want=want)

    def audit(self, n, k):
        r = self.f.api("/staff/ledger/audit", self.admin)
        self.assertEqual(
            (r["transferBatches"], r["transferLegs"], r["mismatches"]),
            (n, k, 0),
            r.get("issues"),
        )
        self.f.cli("audit-wallets")
        self.f.cli("audit-support")

    def test_twelve_routes_and_asset_conservation(self):
        rows = [
            leg(),
            leg("futures", "20"),
            leg("futures", "0.2", "BNB"),
            leg("spot", "0.01", "BTC"),
            leg("spot", "0.1", "ETH"),
            leg("margin:ETH", "0.1", "ETH"),
            leg("margin:SOL", "0.00000001", "SOL"),
            leg("margin:BNB", "1", "BNB"),
        ]
        rows += [leg("margin:" + s, "1") for s in ("ETH", "BTC", "BNB", "SOL")]
        q = self.plan(rows)
        self.assertEqual(self.wallet(self.a), 1000)
        self.assertEqual(q["terms"]["items"], rows)
        r = self.send(q)
        self.assertEqual(r["terms"], q["terms"])
        self.assertEqual(len(r["postings"]), 12)
        self.assertEqual(len({p["reference"] for p in r["postings"]}), 12)
        self.assertEqual(self.wallet(self.a), 964)
        self.assertEqual(self.wallet(self.a, "margin:SOL", "SOL"), D("0.00000001"))
        self.assertEqual(self.wallet(self.a, "futures", "BNB"), D("0.2"))
        for asset, total in [
            ("USDT", 1000),
            ("ETH", D("0.5")),
            ("BTC", D("0.01")),
            ("BNB", 2),
            ("SOL", 10),
        ]:
            self.assertEqual(
                sum(
                    D(w["free"]) + D(w["held"])
                    for w in self.me(self.a)["wallets"]
                    if w["asset"] == asset
                ),
                total,
            )
        self.assertEqual(self.send(q), r)
        self.assertEqual(self.resolve(q)["item"], r)
        other = self.send(
            self.plan(
                [
                    leg("spot", "0.1", "ETH", "margin:ETH"),
                    leg("spot", "0.1", "ETH"),
                    leg("spot", "1", "USDT", "futures"),
                    leg("spot", "1", "USDT", "margin:SOL"),
                ]
            )
        )
        self.assertEqual(self.wallet(self.a, "spot", "ETH"), D("0.3"))
        self.assertEqual(len(other["terms"]["balances"]), 6)
        self.audit(2, 16)

    def test_wrong_routes_totals_duplicates_and_signatures(self):
        rows = [
            [leg(), leg()],
            [],
            [leg()] * 13,
            [leg("futures", "1", "BTC")],
            [leg("spot", "1", "XLAN")],
            [leg("margin:SOL", "1", "ETH")],
            [leg("lending")],
            [leg("funding")],
            [leg("spot", "600"), leg("futures", "401")],
            [leg(), leg("futures", "1", "USDT", "spot")],
        ]
        rows.extend(
            [
                [leg("spot", x)]
                for x in ("0", "1.0", "-1", "1.000000001", "1000000001", "1e3", 1, None)
            ]
        )
        for bad in rows:
            self.plan(bad, want=422)
        for who in (self.admin, self.agent):
            self.plan(who=who, want=422)
        q = self.plan()
        for k in ["owner", "items", "balances", "expiresMs", "id"]:
            bad = deepcopy(q)
            bad["terms"][k] = {
                "id": str(uuid.uuid4()),
                "owner": self.other,
                "items": [leg("spot", "999")],
                "balances": [],
                "expiresMs": q["terms"]["expiresMs"] + 1,
            }[k]
            self.send(bad, want=422)
        self.send(q, nonce=uuid.uuid4().hex, want=422)
        self.send(q, who=self.b, want=422)
        self.resolve(q, who=self.b, want=422)
        self.f.api(
            "/command", self.a, {**intent(q), "owner": "spoofed"}, key(q), want=422
        )
        self.assertEqual(self.wallet(self.a), 1000)
        self.audit(0, 0)

    def test_account_change_aba_freeze_and_switched_device(self):
        from test_email_security import new_device

        q = self.plan()
        self.move(self.a, "spot", 1)
        self.move(self.a, "funding", 1, source="spot")
        self.send(q, want=422)
        q = self.plan()
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="测试冻结",
        )
        self.send(q, want=403)
        self.plan(want=403)
        self.assertEqual(self.resolve(q)["status"], "abandoned")
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=False,
            reason="确认放行",
        )
        q = self.plan()
        device = new_device()
        token = self.f.api(
            "/login",
            data={
                **self.credentials,
                **self.f.email_proof("device", self.credentials, device),
            },
            device=device,
        )["token"]
        self.send(q, want=401)
        self.f.api("/command", token, intent(q), key(q), device=device, want=422)
        self.audit(0, 0)

    def test_margin_multi_debit_and_held_collateral(self):
        self.setup_loan()
        self.plan([leg("spot", "40", "USDT", "margin:ETH")])
        self.plan([leg("funding", "45", "USDT", "margin:ETH")])
        self.plan(
            [
                leg("funding", "45", "USDT", "margin:ETH"),
                leg("spot", "40", "USDT", "margin:ETH"),
            ],
            want=422,
        )
        self.plan(
            [leg("spot", "99", "USDT", "margin:ETH"), leg("margin:ETH", "0.4", "ETH")],
            want=422,
        )
        self.send(
            self.plan(
                [
                    leg("spot", "20", "USDT", "margin:ETH"),
                    leg("margin:BNB", "30", "USDT", "margin:ETH"),
                ]
            )
        )
        self.assertEqual(self.wallet(self.a, "margin:ETH"), 150)
        self.assertEqual(self.wallet(self.a, "margin:BNB"), 30)
        self.f.cmd(
            self.a,
            "order",
            symbol="ETH",
            venue="spot",
            side="buy",
            type="limit",
            price="1000",
            quantity="0.01",
        )
        held = self.wallet(self.a, "spot", "USDT", "held")
        self.assertGreater(held, 0)
        self.plan([leg("funding", "20", "USDT", "spot")], want=422)
        self.send(self.plan([leg("funding", "1", "USDT", "spot")]))
        self.assertEqual(self.wallet(self.a, "spot", "USDT", "held"), held)
        self.audit(2, 3)

    def test_failure_in_last_leg_rolls_back_everything(self):
        q = self.plan()
        before = self.me(self.a)["wallets"]
        self.sql(
            "CREATE TRIGGER reject_last BEFORE INSERT ON transfer_legs WHEN NEW.position=1 BEGIN SELECT RAISE(ABORT,'intentional fixture failure');END"
        )
        self.send(q, want=(422, 500))
        self.assertEqual(self.me(self.a)["wallets"], before)
        self.assertEqual(
            self.sql("SELECT count(*) FROM commands WHERE nonce=?", (key(q),)), [(0,)]
        )
        self.audit(0, 0)
        self.sql("DROP TRIGGER reject_last")
        self.send(q)
        self.audit(1, 2)

    def test_two_services_and_recovery_fence(self):
        q = self.plan()
        with second_service(self.f) as peer, ThreadPoolExecutor(max_workers=6) as pool:
            # Two processes share the same ledger, signing key and operation nonce.
            results = list(
                pool.map(
                    lambda i: self.send(q, server=peer if i % 2 else self.f), range(6)
                )
            )
            self.assertTrue(all(x == results[0] for x in results))
            self.assertEqual(self.resolve(q, server=peer)["item"], results[0])
            self.assertEqual(self.send(q, server=peer), results[0])
            nextq = self.plan()
            self.assertEqual(self.resolve(nextq, server=peer)["status"], "abandoned")
            self.assertEqual(self.resolve(nextq)["status"], "abandoned")
            self.send(nextq, want=422)
            q2 = self.plan()

            def contest(i):
                return (
                    self.resolve(q2, server=peer)
                    if i % 2
                    else self.send(q2, want=(200, 422))
                )

            race = list(pool.map(contest, range(6)))
            decision = self.resolve(q2)
            for idx, x in enumerate(race):
                if idx % 2:
                    self.assertEqual(x, decision)
                elif decision["item"]:
                    self.assertEqual(x, decision["item"])
                else:
                    self.assertNotIn("postings", x)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.send(q), results[0])
        self.assertEqual(self.resolve(q2), decision)
        self.send(nextq, want=422)
        n = 1 + int(bool(decision["item"]))
        self.assertEqual(self.wallet(self.a), 1000 - 32 * n)
        self.audit(n, 2 * n)

    def test_journal_pagination_private_support_and_desk(self):
        r = self.send(self.plan())
        for _ in range(3):
            self.send(self.plan([leg("spot", "0.00001", "ETH")]))
        head = self.history(limit=2)
        tail = self.history(before=head["next"], limit=2)
        self.assertEqual(tail["items"][-1], r)
        self.assertIsNone(tail["next"])
        self.assertEqual(self.history(asset="USDT")["items"], [r])
        self.assertEqual(self.history(reference=r["id"])["items"], [r])
        self.assertEqual(self.history(who=self.b, reference=r["id"])["items"], [])
        self.history(who=self.a, uid=self.uid, want=422)
        self.history(scope="platform", who=self.agent, want=403)
        self.history(scope="platform", want=403)
        self.history(limit=51, want=422)
        self.history(before="x", want=422)
        for entry, item in zip(r["postings"], r["terms"]["items"]):
            ref = entry["reference"]
            self.assertEqual(
                self.history(
                    who=self.admin, scope="platform", reference=ref, uid=self.uid
                )["items"],
                [r],
            )
            for k, w in [("credit", item["to"]), ("debit", item["from"])]:
                route = "/wallets/history?" + urlencode(
                    {
                        "asset": "USDT",
                        "wallet": w,
                        "limit": 1,
                        "before": int(entry[k]) + 1,
                    }
                )
                row = self.f.api(route, self.a)["items"][0]
                self.assertEqual(
                    (row["seq"], row["ref"], row["transfer_batch"]),
                    (entry[k], ref, r["id"]),
                )
            t = self.f.cmd(
                self.a,
                "ticket",
                receipt={"type": "transfer", "id": ref},
                body="核对本笔",
            )["id"]
            self.f.cmd(self.agent, "claim_ticket", id=t)
            card = self.f.api("/tickets/" + t + "/messages", self.agent)["caseReceipt"][
                "current"
            ]
            self.assertEqual(card["amount"], item["amount"])
            self.assertNotIn("balances", card)
            self.assertNotIn("items", card)
            self.assertNotIn(r["id"], str(card))
        self.audit(4, 5)

    def test_audit_detects_modified_indices_and_missing_receipts(self):
        self.send(self.plan())
        self.audit(1, 2)
        self.f.stop()
        for i, tamper in enumerate(
            [
                "DROP TRIGGER transfer_legs_no_update;UPDATE transfer_legs SET amount=amount+1",
                "DROP TRIGGER transfer_batches_no_delete;DELETE FROM transfer_batches",
                "UPDATE commands SET fingerprint='0' WHERE nonce LIKE 'bt-%'",
            ]
        ):
            path = self.f.path / ("tamper" + str(i) + ".db")
            with (
                closing(sqlite3.connect(self.f.db)) as db,
                closing(sqlite3.connect(path)) as copy,
                copy,
            ):
                db.backup(copy)
                with self.assertRaises(sqlite3.IntegrityError):
                    copy.execute("DELETE FROM transfer_legs")
                copy.executescript(tamper)
            command(self.f, "audit-wallets", db=path, ok=False)

    def test_c2c_proceeds_to_spot_margin_perp_rewards_and_back(self):
        from test_c2c_express import ExpressCase

        f, a, b = self.f, self.a, self.b
        f.cmd(b, "sandbox_fund")
        f.cmd(b, "sandbox_trade_assets")
        self.move(b, "spot", "0.3", "ETH")
        self.move(b, "futures", "200")
        self.move(a, "margin:BTC", "1000")
        self.assertEqual(self.wallet(a), 0)
        seller, _ = ExpressCase.merchant(self, "batch-seller")
        ad = ExpressCase.ad(self, seller, "7", stock="200", high="120")
        trade = f.cmd(a, "p2p_order", ad=ad, quantity="100", channel="bank")["id"]
        f.cmd(a, "sandbox_pay", id=trade)
        f.release(seller, trade)
        self.assertEqual(self.wallet(a), 100)
        self.wait_for(
            lambda: (f.api("/market?venue=perp&symbol=SOL")["mark"] or {}).get("fresh")
        )
        self.send(
            self.plan(
                [leg("spot", "30"), leg("margin:ETH", "40"), leg("futures", "30")]
            )
        )
        self.assertEqual(self.wallet(a), 0)
        self.order(b, "sell", "0.01", "2000")
        self.order(a, "buy", "0.01", "2000")
        self.assertEqual(self.wallet(a, "spot", "ETH"), D("0.01"))
        self.assertEqual(self.wallet(a, "spot"), 10)
        self.borrow(amount="20")
        self.order(b, "sell", "0.025", "2000")
        self.order(a, "buy", "0.025", "2000", wallet="margin:ETH")
        self.assertEqual(self.wallet(a, "margin:ETH"), 10)
        self.order(b, "buy", "0.025", "2000")
        self.order(a, "sell", "0.025", "2000", wallet="margin:ETH")
        f.cmd(a, "repay", symbol="ETH", asset="USDT", repayAll=True)
        self.assertGreater(self.wallet(a, "margin:ETH"), 39)
        f.cmd(
            self.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=200,
            takerPpm=500,
            expected="0",
        )
        f.cmd(
            a, "set_xlan_mode", mode="auto", expected=f.api("/fees/xlan", a)["revision"]
        )
        args = {"venue": "perp", "sym": "SOL", "leverage": 10}
        self.order(a, "buy", "1", 100, **args)
        self.order(b, "sell", "1", 100, **args)
        pos = f.api("/positions/risk?symbol=SOLUSDT", a)["selected"]["id"]
        self.assertEqual(f.api("/fees/xlan", a)["available"], "0.001")
        self.order(b, "buy", "1", 100, **args, intent="close", contract=pos)
        self.order(a, "sell", "1", 100, **args, intent="close", contract=pos)
        self.assertEqual(self.wallet(a, "futures"), D("29.93"))
        self.assertEqual(self.wallet(a), D("0.001"))
        margin = self.wallet(a, "margin:ETH")
        self.send(
            self.plan(
                [
                    leg("funding", "10", "USDT", "spot"),
                    leg("funding", "0.01", "ETH", "spot"),
                    leg("funding", str(margin), "USDT", "margin:ETH"),
                    leg("funding", "29.93", "USDT", "futures"),
                ]
            )
        )
        self.assertEqual(self.wallet(a), D("39.931") + margin)
        self.assertEqual(self.wallet(a, "funding", "ETH"), D("0.51"))
        for w in ("spot", "margin:ETH", "futures"):
            self.assertEqual(self.wallet(a, w), 0)
        self.audit(2, 7)
        f.cli("audit-trade-fees")
        f.cli("audit-spot-settlements")
        self.assertEqual(
            f.api("/c2c/reconciliation", self.admin)["summary"]["mismatches"], 0
        )
