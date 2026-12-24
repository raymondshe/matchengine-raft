"""Funded ETH isolated conditional orders through public and device-bound HTTP entry points."""

import sqlite3
import uuid
from contextlib import closing
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal
from threading import Barrier

from fixture import Instance
from test_platform import PlatformCase
from test_spot_conditions import leg
from test_c2c_incoming import second_service
from test_ledger_recovery import command

WALLET = "margin:ETH"
S = 10**8


class CreditCase(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.admin = self.f.api("/login", data=self.f.staff["平台管理员"])["token"]
        self.support = self.f.api("/login", data=self.f.staff["客服坐席"])["token"]
        self.a, self.uid, self.credentials = self.user("conditional-borrower")
        self.m, self.mid, _ = self.user("conditional-book")
        self.c, _, _ = self.user("conditional-print")
        for token in (self.m, self.c):
            self.credit(token, 5000)
            self.credit(token, 2, native=True)
            self.move(token, "spot", 5000)
            self.move(token, "spot", 2, "ETH")
        self.credit(self.admin, 4000)
        self.credit(self.admin, 2, native=True)
        for asset, q in (("ETH", "2"), ("USDT", "4000")):
            self.f.cmd(self.admin, "fund_pool", asset=asset, quantity=q)
        self.print_at(2000)

    def collateral(self, cash=30, eth=".25"):
        for coin, amount in (("USDT", cash), ("ETH", eth)):
            if Decimal(str(amount)) > 0:
                self.credit(self.a, amount, native=(coin == "ETH"))
                self.move(self.a, WALLET, amount, coin)

    def print_at(self, price):
        self.order(self.m, "sell", ".01", price)
        self.order(self.c, "buy", ".01", price)

    def place(
        self,
        *,
        side="buy",
        take=None,
        stop=None,
        mode="MARGIN_BUY",
        nonce=None,
        want=200,
        who=None,
        **more,
    ):
        return self.f.cmd(
            who or self.a,
            "spot_condition",
            symbol="ETH",
            wallet="margin",
            side=side,
            quantity=more.pop("quantity", ".1"),
            takeProfit=take,
            stopLoss=stop,
            sideEffectType=mode,
            nonce=nonce,
            want=want,
            **more,
        )

    def terms(self):
        return dict(
            take=leg("maker", 1950), stop=leg("limit", 2100, 2050), maxBorrow="180"
        )

    def row(self, plan):
        return self.f.api("/spot/conditions?id=" + plan, self.a)["items"][0]

    def events(self, plan, query=""):
        return self.f.api("/margin/history?plan=" + plan + query, self.a)

    def audit(self):
        r = self.f.api("/margin/conditions/audit", self.admin)
        self.assertEqual(r["mismatches"], 0, r)
        self.f.cli("audit-wallets")
        return r

    def principal(self, coin):
        return Decimal(self.me(self.a)["marginAccount"]["assets"][coin]["principal"])

    def loan(self, coin, q):
        return self.f.cmd(self.a, "borrow", asset=coin, symbol="ETH", quantity=str(q))

    def cancel(self, plan):
        return self.f.cmd(self.a, "cancel_spot_condition", id=plan)


class MarginConditions(CreditCase):
    def test_one_oco_loan_stays_with_either_leg_through_partial_fill_restart_and_cancel(
        self,
    ):
        self.collateral()
        args = self.terms()
        nonce = uuid.uuid4().hex
        self.place(**{**args, "maxBorrow": "179.99"}, want=422)
        ack = self.place(**args, nonce=nonce)
        self.assertEqual(self.place(**args, nonce=nonce), ack)
        plan = ack["id"]
        terms = ack["marginCredit"]
        origin = terms["borrowReference"]
        self.assertEqual(
            (terms["initialReserve"], terms["borrowed"], terms["borrowReserve"]),
            ("210", "180", "180"),
        )
        self.assertEqual(self.wallet(self.a, WALLET, field="held"), 210)
        self.assertEqual(self.principal("USDT"), 180)
        self.f.stop()
        self.f.start()
        self.order(self.m, "sell", ".04", 1950)
        p = self.row(plan)
        self.assertEqual(
            (
                p["winner"],
                p["order"]["filled"],
                p["reserved"],
                p["marginCredit"]["borrowReserve"],
            ),
            ("takeProfit", "0.04", "117", "117"),
        )
        self.assertEqual(p["marginCredit"]["borrowReference"], origin)
        self.f.cmd(self.a, "cancel_order", id=ack["makerId"])
        self.assertEqual(self.wallet(self.a, WALLET, field="held"), 0)
        events = self.events(plan)["items"]
        self.assertEqual(sum(e["action"] == "borrow" for e in events), 1)
        self.assertEqual(
            {e["source"] for e in events}, {"condition", "cancel", "condition_surplus"}
        )
        self.assertAlmostEqual(self.principal("USDT"), Decimal("48"), places=4)
        self.audit()

    def test_triggered_limit_inherits_original_loan_and_failed_fok_returns_policy_amount(
        self,
    ):
        self.collateral()
        ack = self.place(**self.terms())
        plan = ack["id"]
        self.order(self.m, "sell", ".04", 2070)
        self.print_at(2050)
        p = self.row(plan)
        self.assertEqual(
            (p["winner"], p["state"], p["order"]["filled"]),
            ("stopLoss", "working", "0.04"),
        )
        self.assertNotEqual(p["order"]["id"], ack["makerId"])
        self.assertEqual(
            sum(e["action"] == "borrow" for e in self.events(plan)["items"]), 1
        )
        self.assertEqual(self.wallet(self.a, WALLET, field="held"), 126)
        self.cancel(plan)
        self.assertAlmostEqual(self.principal("USDT"), Decimal("52.8"), places=4)
        self.print_at(2000)
        for keep in (False, True):
            before = self.principal("USDT")
            one = self.place(
                stop=leg("limit", 2090, 2030, "FOK"),
                mode="AUTO_BORROW_REPAY",
                autoRepayAtCancel=not keep,
            )
            self.print_at(2030)
            r = self.row(one["id"])
            self.assertEqual(
                (r["state"], r["order"]["filled"], r["reserved"]), ("expired", "0", "0")
            )
            self.assertAlmostEqual(
                self.principal("USDT"),
                before + (Decimal(one["marginCredit"]["borrowed"]) if keep else 0),
                places=4,
            )
            self.print_at(2000)
        self.audit()

    def test_net_fill_repayment_links_to_exact_trade_limit_fee_and_unrelated_manual_loan(
        self,
    ):
        self.collateral(cash=600, eth=0)
        self.loan("ETH", ".12")
        self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="spot",
            symbol="ETH",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )
        oid = self.place(stop=leg("limit", 2040, 2030), mode="AUTO_REPAY")["id"]
        self.order(self.m, "sell", ".04", 2035)
        self.print_at(2030)
        p = self.row(oid)
        self.assertEqual(p["order"]["filled"], "0.04")
        self.order(self.m, "sell", ".06", 2040)
        r = self.row(oid)
        self.assertEqual(r["state"], "filled")
        page = self.events(oid, "&limit=1")
        a = page["items"][0]
        b = self.events(oid, "&before=" + page["next"])["items"][0]
        self.assertEqual([a["amount"], b["amount"]], ["0.05997", "0.03996"])
        self.assertNotEqual(a["fill"]["seq"], b["fill"]["seq"])
        self.assertEqual((a["fill"]["price"], b["fill"]["price"]), ("2040", "2035"))
        self.assertEqual(
            self.f.api("/orders/receipt?order=" + a["order"], self.a)["detail"][
                "sideEffectType"
            ],
            "AUTO_REPAY",
        )
        self.assertAlmostEqual(self.principal("ETH"), Decimal(".02007"), places=5)
        self.f.api("/margin/history?plan=" + oid, self.c, want=404)
        self.f.api("/margin/history?scope=platform&plan=" + oid, self.support, want=403)
        self.f.api("/margin/conditions/audit", self.a, want=403)
        self.f.api("/margin/history?plan=" + oid + "&before=999999", self.a, want=422)
        self.assertEqual(
            self.f.api("/margin/history?scope=platform&plan=" + oid, self.admin)[
                "owner"
            ],
            self.uid,
        )
        self.audit()

    def test_external_repayment_prevents_stale_condition_from_retiring_later_borrow(
        self,
    ):
        self.collateral()
        first = self.place(**self.terms())["id"]
        self.credit(self.a, 220)
        self.move(self.a, WALLET, 220)
        self.f.cmd(self.a, "repay", symbol="ETH", asset="USDT", repayAll=True)
        self.loan("USDT", 40)
        self.cancel(first)
        events = self.events(first)["items"]
        self.assertEqual(
            [(e["source"], e["allocatedPrincipal"]) for e in events],
            [("manual", "180"), ("condition", None)],
        )
        self.assertEqual(self.principal("USDT"), 40)
        self.assertEqual(self.row(first)["marginCredit"]["openPrincipal"], "0")
        self.audit()

    def test_reduction_self_trade_and_bulk_cancel_return_exact_shared_collateral(self):
        self.collateral()
        plan = self.place(**self.terms())["id"]
        old = self.row(plan)
        reduction = self.f.cmd(
            self.a,
            "reduce_spot_condition",
            id=plan,
            expected=old["reductionTerms"],
            remaining=".08",
        )
        self.assertEqual(reduction["released"], "42")
        self.assertGreater(Decimal(reduction["marginReturn"]["repaid"]), 0)
        self.assertEqual(
            Decimal(reduction["marginReturn"]["available"])
            + Decimal(reduction["marginReturn"]["repaid"]),
            42,
        )
        self.f.cmd(
            self.a,
            "reduce_spot_condition",
            id=plan,
            expected=old["reductionTerms"],
            remaining=".06",
            want=409,
        )
        self.order(
            self.a,
            "sell",
            ".02",
            1950,
            wallet="margin",
            selfTradePreventionMode="DECREMENT",
        )
        p = self.row(plan)
        self.assertEqual((p["state"], p["preventedQuantity"]), ("armed", "0.02"))
        prevention = self.f.api("/orders/prevented-matches", self.a)["items"][0]
        self.assertEqual(prevention["oco"]["id"], plan)
        self.assertEqual(prevention["oco"]["released"], "3")
        self.assertEqual(prevention["oco"]["repaid"], "3")
        other = self.place(stop=leg("limit", 2090, 2050), quantity=".02")["id"]
        q = self.f.api(
            "/orders/cancel-all/quote",
            self.a,
            dict(wallet=WALLET, symbol="ETH", side="all", category="conditions"),
        )
        self.f.cmd(
            self.a, "cancel_all_orders", nonce=q["id"], authorization=q["authorization"]
        )
        for oid in (plan, other):
            self.assertEqual(self.row(oid)["marginCredit"]["borrowReserve"], "0")
        self.assertAlmostEqual(self.principal("USDT"), 0, places=4)
        self.assertEqual(
            self.f.api("/orders/cancel-all/" + q["id"] + "/audit", self.admin)[
                "mismatches"
            ],
            0,
        )
        self.audit()

    def test_pending_followup_defers_credit_until_working_fill_and_honors_cap(self):
        self.collateral(cash=300, eth=0)

        def group(cap):
            return self.f.cmd(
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
                    takeProfit=leg("maker", 2050),
                    stopLoss=leg("limit", 1890, 1900),
                    sideEffectType="AUTO_BORROW_REPAY",
                    maxBorrow=cap,
                    autoRepayAtCancel=True,
                ),
            )

        failed = group("0.01")
        self.assertEqual(failed["followUp"]["pendingMargin"]["maxBorrow"], "0.01")
        self.assertEqual(self.principal("ETH"), 0)
        self.order(self.m, "sell", ".05", 1950)
        r = self.f.api("/spot/order-lists?id=" + failed["id"], self.a)["items"][0]
        self.assertEqual((r["working"]["state"], r["state"]), ("filled", "rejected"))
        approved = group("0.1")
        self.order(self.m, "sell", ".05", 1950)
        r = self.f.api("/spot/order-lists?id=" + approved["id"], self.a)["items"][0]
        self.assertEqual(r["state"], "armed")
        self.assertEqual(
            self.row(r["plan"])["marginCredit"]["sideEffectType"], "AUTO_BORROW_REPAY"
        )
        self.assertEqual(self.row(r["plan"])["marginCredit"]["borrowed"], "0.04")
        self.assertEqual(self.events(r["plan"])["items"][0]["asset"], "ETH")
        self.f.cmd(
            self.a,
            "cancel_spot_list",
            id=approved["id"],
            expected=r["state"],
            expectedPlan=r["plan"],
        )
        self.audit()

    def test_two_processes_replay_one_borrow_and_regular_sale_repays_two_separate_plans(
        self,
    ):
        self.collateral()
        options = dict(
            kind="spot_condition",
            side="buy",
            symbol="ETH",
            wallet="margin",
            quantity=".1",
            takeProfit=leg("maker", 1950),
            stopLoss=leg("limit", 2100, 2050),
            sideEffectType="AUTO_BORROW_REPAY",
            maxBorrow="210",
        )
        nonce = uuid.uuid4().hex
        with second_service(self.f) as peer, ThreadPoolExecutor(8) as pool:
            go = Barrier(8)

            def replay(i):
                go.wait()
                return (peer if i % 2 else self.f).api(
                    "/command", self.a, options, nonce
                )

            receipts = list(pool.map(replay, range(8)))
            self.assertTrue(all(r == receipts[0] for r in receipts))
            second = peer.api("/command", self.a, options, uuid.uuid4().hex)
        plans = [receipts[0]["id"], second["id"]]
        self.assertEqual(self.principal("USDT"), 390)
        self.order(self.m, "buy", ".2", 2000)
        sale = self.order(
            self.a, "sell", ".2", 2000, wallet="margin", sideEffectType="AUTO_REPAY"
        )["id"]
        receipt = self.f.api("/orders/receipt?order=" + sale, self.a)
        principal = []
        for oid in plans:
            event = self.events(oid)["items"][0]
            self.assertEqual(
                (event["source"], event["plan"], event["order"]), ("fill", None, sale)
            )
            self.assertEqual(event["fill"]["seq"], receipt["items"][0]["seq"])
            principal.append(event["allocatedPrincipal"])
            self.assertEqual(self.row(oid)["marginCredit"]["openPrincipal"], "0")
            self.cancel(oid)
        self.assertEqual(principal, ["180", "210"])
        self.assertEqual(self.principal("USDT"), 0)
        self.audit()

    def test_sell_group_borrows_eth_retires_quote_debt_and_links_the_exact_print(self):
        self.collateral(cash=500, eth=0)
        self.loan("USDT", 50)
        old = self.place(
            side="sell",
            mode="AUTO_BORROW_REPAY",
            take=leg("maker", 2050),
            stop=leg("limit", 1870, 1900),
            maxBorrow=".1",
        )
        self.assertEqual(
            (old["asset"], old["marginCredit"]["borrowed"]), ("ETH", "0.1")
        )
        self.order(self.m, "buy", ".04", 2050)
        p = self.row(old["id"])
        e = next(e for e in self.events(old["id"])["items"] if e["source"] == "fill")
        self.assertEqual(
            (e["asset"], e["principal"], e["fill"]["quantity"]), ("USDT", "50", "0.04")
        )
        d = self.f.api(
            "/orders/receipt?order=" + p["order"]["id"] + "&fill=" + e["fill"]["seq"],
            self.a,
        )
        self.assertEqual(
            (d["detail"]["marginCondition"]["id"], d["items"][0]["seq"]),
            (old["id"], e["fill"]["seq"]),
        )
        self.cancel(old["id"])
        self.assertAlmostEqual(self.principal("ETH"), Decimal(".04"), places=5)
        self.audit()

    def test_failed_replace_rolls_back_and_verified_new_device_prevents_old_session_borrowing(
        self,
    ):
        self.collateral()
        first = self.place(**self.terms())
        initial = self.row(first["id"])
        size = initial["reductionTerms"]
        self.place(
            **{**self.terms(), "maxBorrow": "100"},
            replace=first["id"],
            expectedSize=size,
            want=422,
        )
        self.assertEqual(self.row(first["id"])["marginCredit"], initial["marginCredit"])
        body = dict(
            kind="spot_condition",
            wallet="margin",
            side="buy",
            symbol="ETH",
            quantity=".1",
            takeProfit=leg("maker", 1950),
            stopLoss=leg("limit", 2100, 2050),
            replace=first["id"],
            expectedSize=size,
        )
        self.f.api("/command", self.a, body, uuid.uuid4().hex, want=422)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="条件委托核查",
        )
        body.update(sideEffectType="MARGIN_BUY", maxBorrow="180")
        self.f.api("/command", self.a, body, uuid.uuid4().hex, want=403)
        self.assertEqual(self.row(first["id"])["state"], "cancelled")
        self.assertEqual(self.row(first["id"])["marginCredit"]["borrowReserve"], "0")
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=False,
            reason="核查完成",
        )
        reopened = self.place(**self.terms())
        body.update(
            replace=reopened["id"],
            expectedSize=self.row(reopened["id"])["reductionTerms"],
        )
        device = uuid.uuid4().hex * 2
        proof = self.f.email_proof("device", self.credentials, device)
        fresh = self.f.api("/login", data={**self.credentials, **proof}, device=device)[
            "token"
        ]
        self.f.api("/margin/history?plan=" + first["id"], self.a, want=401)
        key = uuid.uuid4().hex
        self.f.api("/command", self.a, body, key, want=401)
        replaced = self.f.api("/command", fresh, body, key, device=device)
        self.assertEqual(
            replaced, self.f.api("/command", fresh, body, key, device=device)
        )
        self.assertEqual(replaced["replaces"], reopened["id"])
        self.assertEqual(
            self.f.api("/spot/conditions?id=" + reopened["id"], fresh, device=device)[
                "items"
            ][0]["state"],
            "cancelled",
        )
        self.audit()

    def test_rollback_on_loan_allocation_failure_and_inconsistent_backup(self):
        self.collateral()
        oid = self.place(**self.terms())["id"]
        before = self.row(oid)
        nonce = uuid.uuid4().hex
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "CREATE TRIGGER fixture_stop_credit BEFORE INSERT ON spot_margin_allocations BEGIN SELECT RAISE(ABORT,'fixture'); END"
            )
        self.f.cmd(self.a, "cancel_spot_condition", id=oid, nonce=nonce, want=500)
        self.assertEqual(self.row(oid)["reserved"], before["reserved"])
        self.assertEqual(self.principal("USDT"), 180)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER fixture_stop_credit")
        self.f.cmd(self.a, "cancel_spot_condition", id=oid, nonce=nonce)
        self.audit()
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER spot_margin_fixed_allocation")
            db.execute(
                "UPDATE spot_margin_allocations SET principal=principal-1 WHERE plan=? AND principal>1",
                (oid,),
            )
        audit = self.f.api("/margin/conditions/audit", self.admin)
        self.assertGreater(audit["mismatches"], 0)
        key = self.f.path / "recover.key"
        recipient = command(self.f, "ledger-recovery-key", key)["recipient"]
        command(self.f, "backup-ledger", recipient, self.f.path / "archive", ok=False)

    def test_only_assigned_support_sees_the_original_group_share_in_an_order_consultation(
        self,
    ):
        self.collateral()
        plan = self.place(**self.terms())
        key = {"type": "order", "id": plan["makerId"]}
        terms = self.f.api("/tickets/receipt", self.a, key)["current"][
            "marginCondition"
        ]
        self.assertEqual(
            terms,
            {
                "id": plan["id"],
                "asset": "USDT",
                "sideEffectType": "MARGIN_BUY",
                "borrowed": "180",
                "legBorrowReserveAtPlacement": "165",
            },
        )
        self.f.api("/tickets/receipt", self.c, key, want=422)
        tid = self.f.cmd(self.a, "ticket", receipt=key, body="核对本组冻结借款")["id"]
        endpoint = "/tickets/" + tid + "/messages"
        self.assertIsNone(self.f.api(endpoint, self.support)["caseReceipt"])
        self.f.cmd(self.support, "claim_ticket", id=tid)
        card = self.f.api(endpoint, self.support)["caseReceipt"]
        self.assertEqual(card["initial"]["marginCondition"], terms)
        self.cancel(plan["id"])
        self.assertEqual(
            self.f.api(endpoint, self.support)["caseReceipt"]["current"][
                "marginCondition"
            ],
            terms,
        )
        reply = self.f.cmd(
            self.support,
            "message",
            id=tid,
            body="本组设单时借入 180 USDT，挂单侧初始占用 165 USDT。",
        )["seq"]
        self.f.cmd(self.a, "chat_read", id=tid, seq=reply)
        self.f.cmd(self.support, "unclaim_ticket", id=tid)
        self.assertIsNone(self.f.api(endpoint, self.support)["caseReceipt"])
        self.f.cli("audit-support")
        self.audit()

    def test_zero_credit_cap_preserves_precision_and_a_missing_no_loan_authorization_cannot_be_restored(
        self,
    ):
        self.collateral(cash=600)
        for cap in ("0.00000000", ".0"):
            plan = self.place(
                take=leg("maker", 1950), stop=leg("limit", 2100, 2050), maxBorrow=cap
            )
            self.assertEqual(
                (plan["marginCredit"]["maxBorrow"], plan["marginCredit"]["borrowed"]),
                ("0", "0"),
            )
            self.cancel(plan["id"])
        self.place(
            take=leg("maker", 1950),
            stop=leg("limit", 2100, 2050),
            maxBorrow="0.000000000",
            want=422,
        )
        copy = self.f.path / "incomplete-no-loans.sqlite3"
        with (
            closing(sqlite3.connect(self.f.db)) as source,
            closing(sqlite3.connect(copy)) as db,
            db,
        ):
            source.backup(db)
            self.assertEqual(
                db.execute(
                    "SELECT COUNT(*) FROM margin_loan_events WHERE source='condition'"
                ).fetchone(),
                (0,),
            )
            db.execute("DROP TRIGGER spot_margin_leg_history")
            db.execute("DROP TRIGGER spot_margin_end_reserve")
            for t in (
                "spot_margin_allocations",
                "spot_margin_events",
                "spot_margin_legs",
                "spot_margin_adjustments",
                "spot_list_margin_terms",
                "spot_margin_plans",
            ):
                db.execute("DROP TABLE " + t)
        command(self.f, "audit-margin-conditions", db=copy, ok=False)
        command(self.f, "init-staff", db=copy, ok=False)
        self.audit()
