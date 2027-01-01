"""Per-pair borrowing limits with real balances, automatic loans and signed commands."""

import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode

import test_balance_sizing as sizes
import test_margin_conditions as conditions
import test_scaled as scaled
import test_trade_cooling as cooling
import test_transfer_batches as transfers
from interest_time import shift_loan
from test_c2c_incoming import second_service
from test_ledger_recovery import command

W = "margin:ETH"
PATH = "/margin/limits"


class Limits(conditions.CreditCase):
    def read(self, s="ETH", want=200, who=None, **params):
        return self.f.api(
            PATH + "?" + urlencode(dict(symbol=s, **params)), who or self.a, want=want
        )

    def risk(self, s="ETH"):
        return self.f.api("/margin/risk?symbol=" + s, self.a)["account"]

    def cap(self, factor, s="ETH", want=200, version=None, **kw):
        if version is None:
            version = self.read(s)["revision"]
        return self.f.cmd(
            self.a,
            "margin_limit",
            symbol=s,
            factor=factor,
            expected=version,
            want=want,
            **kw,
        )

    def draw(self, q, coin="USDT", s="ETH", want=200):
        return self.f.cmd(
            self.a, "borrow", asset=coin, symbol=s, quantity=str(q), want=want
        )

    def check(self, n):
        for name, field in [
            ("audit-wallets", "marginLimitChecks"),
            ("audit-isolated-margin", "limitChecks"),
        ]:
            r = command(self.f, name)
            self.assertEqual((r["mismatches"], r[field]), (0, n), r)
        self.f.cli("audit-support")

    def test_both_assets_current_limits_and_transfer_equity(self):
        self.collateral(100, 0)
        p = self.risk()["leverageLimit"]
        self.assertEqual(
            (p["revision"], p["factor"], p["current"]), ("0", "3", "1.0000")
        )
        self.assertEqual(
            [i["quote"] for i in p["options"]], ["0", "50", "100", "150", "200"]
        )
        self.assertEqual(
            [i["base"] for i in p["options"]], ["0", "0.025", "0.05", "0.075", "0.1"]
        )
        self.cap("2")
        self.assertEqual(self.risk()["assets"]["USDT"]["maxBorrow"], "100")
        self.draw("100.00000001", want=422)
        self.draw(".05000001", "ETH", want=422)
        self.draw(60)
        self.draw(".01", "ETH")
        self.move(self.a, "spot", "21", source=W, want=422)
        self.move(self.a, "spot", "19", source=W)
        self.cap("1")
        self.assertFalse(self.risk()["leverageLimit"]["options"][0]["within"])
        self.draw("0.00000001", want=422)
        self.move(self.a, "spot", ".01", source=W, want=422)
        self.move(self.a, W, 5, source="spot")
        self.f.cmd(self.a, "repay", symbol="ETH", asset="USDT", repayAll=True)
        self.f.cmd(self.a, "repay", symbol="ETH", asset="ETH", repayAll=True)
        self.move(self.a, "spot", 20, source=W)
        self.assertEqual(self.risk()["leverageLimit"]["current"], "1.0000")
        first, second = self.read()["items"]
        self.assertEqual(
            (first["draws"], first["transfers"], second["draws"], second["transfers"]),
            (0, 1, 2, 1),
        )
        self.cap("3")
        self.draw(5)
        self.check(4)

    def test_four_markets_independent_revision_raising_and_history(self):
        self.credit(self.a, 500)
        for s, f in zip(["BTC", "ETH", "BNB", "SOL"], ["1", "1.5", "2", "2.5"]):
            self.move(self.a, "margin:" + s, 100)
            self.cap(f, s)
        accounts = self.me(self.a)["marginAccounts"]
        for s, n in zip(["BTC", "ETH", "BNB", "SOL"], [0, 50, 100, 150]):
            self.assertEqual(accounts[s]["assets"]["USDT"]["maxBorrow"], str(n))
            self.draw(str(Decimal(n) + Decimal(".00000001")), s=s, want=422)
            if n:
                self.draw(n, s=s)
        for f in ["2", "1", "3", "1.5", "1"]:
            self.cap(f, "BTC")
        p = self.read("BTC", limit=3)
        self.assertEqual([x["revision"] for x in p["items"]], ["6", "5", "4"])
        self.assertEqual(p["next"], "4")
        self.assertEqual(
            [x["revision"] for x in self.read("BTC", before="4")["items"]],
            ["3", "2", "1"],
        )
        self.check(3)

    def test_percentage_auto_draw_rechecked_after_tightening(self):
        self.collateral(100, 0)
        self.cap("2")
        terms = sizes.BalanceSizing.terms(
            self,
            wallet=W,
            price="2000",
            percent=100,
            sideEffectType="AUTO_BORROW_REPAY",
        )
        q = sizes.BalanceSizing.size(self, self.a, terms)
        self.assertEqual(
            (q["available"], q["borrowable"], q["input"]), ("100", "100", "0.1")
        )
        old = sizes.BalanceSizing.ticket(self, terms, q)
        self.cap("1.5")
        self.f.cmd(self.a, "balance_order", want=422, **old)
        q = sizes.BalanceSizing.size(self, self.a, terms)
        self.assertEqual(q["borrow"], "50")
        r = self.f.cmd(
            self.a, "balance_order", **sizes.BalanceSizing.ticket(self, terms, q)
        )
        self.assertEqual(self.wallet(self.a, W, field="held"), 150)
        self.assertEqual(self.principal("USDT"), 50)
        self.cap("1")
        self.f.cmd(self.a, "cancel_order", id=r["id"])
        self.assertLess(self.principal("USDT"), Decimal(".01"))
        self.check(1)

    def test_auto_sell_order_and_oco_reservations_are_bounded(self):
        self.collateral(100, 0)
        self.cap("1.5")
        args = dict(wallet="margin", sideEffectType="MARGIN_BUY", maxBorrow=".1")
        self.order(self.a, "sell", ".026", 2050, want=422, **args)
        order = self.order(self.a, "sell", ".024", 2050, **args)
        self.assertEqual(self.principal("ETH"), Decimal(".024"))
        self.f.cmd(self.a, "cancel_order", id=order["id"])
        self.place(**self.terms(), want=422)
        self.cap("2.5")
        ticket = self.place(**self.terms())
        self.assertEqual(ticket["marginCredit"]["borrowed"], "110")
        self.cap("1")
        self.cancel(ticket["id"])
        self.f.cli("audit-margin-conditions")
        self.check(2)

    def test_batch_preview_and_changed_limit_block_the_entire_group(self):
        self.collateral(100, 0)
        self.draw(70)
        legs = [transfers.leg(t, "20", source=W) for t in ("spot", "funding")]
        q = transfers.Batches.plan(self, legs)
        self.cap("2")
        transfers.Batches.send(self, q, want=422)
        transfers.Batches.plan(self, legs, want=422)
        self.assertEqual(self.wallet(self.a, W), 170)
        legs = [transfers.leg(t, "10", source=W) for t in ("spot", "funding")]
        q = transfers.Batches.plan(self, legs)
        r = transfers.Batches.send(self, q)
        self.assertEqual(transfers.Batches.send(self, q), r)
        self.assertEqual(self.wallet(self.a, W), 150)
        self.check(2)

    def test_single_revision_replay_two_processes_and_same_collateral(self):
        self.collateral(100, 0)
        with second_service(self.f) as peer, ThreadPoolExecutor(4) as pool:
            keys = [uuid.uuid4().hex, uuid.uuid4().hex]

            def lower(i):
                return (peer if i < 2 else self.f).cmd(
                    self.a,
                    "margin_limit",
                    factor=["2", "1.5"][i % 2],
                    expected="0",
                    symbol="ETH",
                    nonce=keys[i % 2],
                    want=(200, 422),
                )

            rows = list(pool.map(lower, range(4)))
            self.assertEqual(sum("marginLimit" in r for r in rows), 2)
            self.assertEqual(rows[:2], rows[2:])
            amount = "40" if self.read()["factor"] == "1.5" else "80"

            def borrow(f):
                return f.cmd(
                    self.a,
                    "borrow",
                    asset="USDT",
                    quantity=amount,
                    symbol="ETH",
                    want=(200, 422),
                )

            self.assertEqual(
                sum("id" in x for x in pool.map(borrow, [self.f, peer])), 1
            )
        self.assertEqual(self.principal("USDT"), Decimal(amount))
        self.check(1)

    def test_cooling_tightens_only_no_hold_on_repayment(self):
        self.collateral(100, 0)
        self.cap("2")
        self.draw("30")
        cooling.MarginBreak.start(self)
        self.cap("1.5")
        self.cap("2", want=403)
        self.assertEqual(
            [x["base"] for x in self.risk()["leverageLimit"]["options"]], ["0"] * 5
        )
        self.f.cmd(self.a, "repay", symbol="ETH", asset="USDT", repayAll=True)
        self.check(1)

    def test_history_visibility_redaction_support_and_restart(self):
        self.collateral(100, 0)
        first = self.cap("1.5")["marginLimit"]
        self.draw("10")
        self.cap("2")
        ref = dict(type="margin_limit", id=first["id"])
        self.f.cmd(self.m, "ticket", receipt=ref, body="其他人的杠杆设置", want=422)
        ticket = self.f.cmd(self.a, "ticket", receipt=ref, body="核对这次杠杆设置")[
            "id"
        ]
        self.f.cmd(self.support, "claim_ticket", id=ticket)
        self.assertEqual(
            self.f.api("/tickets/records?type=margin_limit", self.a)["items"][1]["key"],
            ref,
        )
        self.f.stop()
        self.f.start()
        proof = self.f.api("/tickets/" + ticket + "/messages", self.support)[
            "caseReceipt"
        ]
        self.assertEqual(proof["initial"], first)
        self.assertEqual(proof["current"], first)
        self.assertFalse({"owner", "free", "debt", "draws", "transfers"} & first.keys())
        self.read(who=self.support, scope="platform", uid=self.uid, want=403)
        self.read(who=self.a, scope="platform", uid=self.mid, want=403)
        self.read(uid=self.mid, want=403)
        self.assertEqual(self.read(who=self.m)["items"], [])
        self.assertEqual(
            self.read(who=self.admin, scope="platform", uid=self.uid), self.read()
        )
        self.check(1)

    def test_recovery_and_freeze_forbid_loosening_the_limit(self):
        from run_account_protection import advance_fixture_clock

        self.cap("2")
        for value in (True, False):
            self.f.cmd(
                self.admin,
                "user_control",
                target=self.uid,
                field="frozen",
                value=value,
                reason="逐仓杠杆账户保护测试",
            )
            if value:
                self.cap("3", want=403)
        device = uuid.uuid4().hex + uuid.uuid4().hex

        def proof(purpose):
            return dict(
                purpose=purpose,
                email=self.credentials["email"],
                **self.f.email_proof(purpose, self.credentials, device),
            )

        self.f.api("/auth/protection", data=proof("disable"), device=device)
        advance_fixture_clock(self.f, self.uid)
        password = uuid.uuid4().hex
        self.f.api(
            "/auth/protection",
            data=dict(proof("restore"), password=password, deviceLabel="恢复设备"),
            device=device,
        )
        token = self.f.api(
            "/login", data=dict(self.credentials, password=password), device=device
        )["token"]
        self.read(want=401)

        def submit(factor, version, want):
            return self.f.api(
                "/command",
                token,
                dict(
                    kind="margin_limit", symbol="ETH", factor=factor, expected=version
                ),
                uuid.uuid4().hex,
                device=device,
                want=want,
            )

        submit("3", "1", 422)
        submit("1.5", "1", 200)
        submit("2", "2", 422)
        self.check(0)

    def test_atomic_rollback_if_a_late_loan_event_fails(self):
        self.collateral(100, 0)
        self.cap("1.5")
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("""CREATE TRIGGER interrupted_limit BEFORE INSERT ON margin_loan_events
              WHEN NEW.action='borrow' BEGIN SELECT RAISE(ABORT,'interrupted test draw'); END;""")
        self.draw(10, want=500)
        self.assertEqual(self.wallet(self.a, W), 100)
        self.assertEqual(self.principal("USDT"), 0)
        self.check(0)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER interrupted_limit")
        self.draw(10)
        self.check(1)

    def test_accrued_interest_cannot_be_ignored_when_removing_collateral(self):
        self.collateral(100, 0)
        self.cap("2")
        self.draw("80")
        shift_loan(self.f, self.uid, 86400)
        r = self.risk()
        self.assertLess(Decimal(r["assets"]["USDT"]["maxBorrow"]), Decimal("19.98"))
        self.move(self.a, "spot", "19.99", source=W, want=422)
        self.move(self.a, "spot", "19.95", source=W)
        self.check(2)
        self.f.cmd(self.a, "repay", symbol="ETH", asset="USDT", repayAll=True)
        self.draw(1)
        self.check(3)

    def test_tightening_after_opo_confirmation_rejects_only_the_deferred_borrow(self):
        self.collateral(cash=300, eth=0)
        group = self.f.cmd(
            self.a,
            "spot_order_list",
            venue="spot",
            wallet="margin",
            symbol="ETH",
            side="buy",
            type="limit",
            price="1950",
            quantity=".05",
            followUp=dict(
                sizing="fixed",
                quantity=".14",
                takeProfit=conditions.leg("maker", 2050),
                stopLoss=conditions.leg("limit", 1890, 1900),
                sideEffectType="AUTO_BORROW_REPAY",
                maxBorrow=".1",
                autoRepayAtCancel=True,
            ),
        )
        self.cap("1.5")
        self.order(self.m, "sell", ".05", 1950)
        row = self.f.api("/spot/order-lists?id=" + group["id"], self.a)["items"][0]
        self.assertEqual(
            (row["working"]["state"], row["state"]), ("filled", "rejected")
        )
        self.assertIn("杠杆上限", str(row))
        self.assertEqual(self.principal("ETH"), 0)
        self.assertEqual(self.wallet(self.a, W, "ETH"), Decimal(".05"))
        self.check(0)

    def test_scaled_book_shared_credit_and_stale_preview(self):
        self.collateral(cash=100, eth=0)
        spec = dict(
            market="margin",
            lower="2000",
            upper="2080",
            side="sell",
            effect="MARGIN_BUY",
        )
        q = scaled.Scaled.preview(self, **spec)
        self.cap("1.5")
        scaled.Scaled.submit(self, q, want=422)
        scaled.Scaled.preview(self, **spec, want=422)
        self.assertEqual(self.principal("ETH"), 0)
        self.cap("2")
        r = scaled.Scaled.submit(self, scaled.Scaled.preview(self, **spec))
        self.assertEqual(self.principal("ETH"), Decimal(".03"))
        self.assertEqual(self.read()["items"][0]["draws"], 3)
        self.cap("1")
        scaled.Scaled.stop(self, r["id"])
        self.assertLess(self.principal("ETH"), Decimal(".00001"))
        self.check(3)

    def test_invalid_settings_and_stale_versions(self):
        for v in ["0", " 1", "2.0", 2.5, None, False, "3", "4", "1.1"]:
            self.cap(v, want=422)
        self.cap("2", want=422, extra="ignored")
        self.cap("2", want=422, version=0)
        self.cap("2", "XXX", want=422, version="0")
        self.cap("2")
        self.cap("1", version="0", want=422)
        for user in [self.support, self.admin]:
            self.f.cmd(
                user, "margin_limit", expected="0", symbol="ETH", factor="2", want=422
            )
        self.read(before=0, want=422)
        self.read(limit=31, want=422)
        self.check(0)

    def test_tampered_rule_movement_or_interest_rejected_by_both_audits(self):
        self.collateral(100, 0)
        self.cap("2")
        self.draw("80")
        self.move(self.a, "spot", "15", source=W)
        self.check(2)
        self.f.stop()
        for i, (name, stmt) in enumerate(
            [
                ("ml_update_0", "UPDATE margin_limits SET factor=3"),
                (
                    "ml_update_1",
                    "UPDATE margin_limit_checks SET delta=-1510000000 WHERE delta<0",
                ),
                (
                    "ml_update_1",
                    "UPDATE margin_limit_checks SET mark=mark+1 WHERE mark>0",
                ),
                (
                    "ml_update_2",
                    "UPDATE margin_limit_debts SET principal=0 WHERE principal>0",
                ),
                ("ml_delete_1", "DELETE FROM margin_limit_checks WHERE delta<0"),
            ]
        ):
            out = self.f.path / ("bad-" + str(i) + ".db")
            with (
                closing(sqlite3.connect(self.f.db)) as src,
                closing(sqlite3.connect(out)) as db,
                db,
            ):
                src.backup(db)
                sql = db.execute(
                    "SELECT sql FROM sqlite_schema WHERE name=?", (name,)
                ).fetchone()[0]
                db.execute("DROP TRIGGER " + name)
                db.execute(stmt)
                db.execute(sql)
            for audit in ["audit-wallets", "audit-isolated-margin"]:
                command(self.f, audit, db=out, ok=False)
