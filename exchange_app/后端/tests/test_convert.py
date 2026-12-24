"""Device-bound quotes, inventory, recurring execution and independent financial reconciliation."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal, ROUND_DOWN
import sqlite3
import time
import uuid
from threading import Barrier

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_email_security import new_device

PAIR = dict(**{"from": "USDT", "to": "ETH"}, payWallet="funding", receiveWallet="spot")
DAY = 86400000


class Convert(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.uid, self.creds = self.user("convert-customer")
        self.b, _, _ = self.user("convert-neighbour")
        self.credit(self.a, "100")

    def inventory(
        self, quantity="1", asset="ETH", direction="add", want=200, token=None
    ):
        return self.f.cmd(
            token or self.admin,
            "convert_inventory",
            asset=asset,
            direction=direction,
            quantity=quantity,
            want=want,
        )

    def funded(self, quantity="1"):
        self.credit(self.admin, quantity, native=True)
        self.inventory(quantity)

    def quote(self, amount="20", unit="from", token=None, want=200, pair=None):
        return self.f.api(
            "/convert/quote",
            token or self.a,
            dict(pair=pair or PAIR, unit=unit, amount=amount),
            want=want,
        )

    def plan(self, mode, amount="20", want=200, **kw):
        return self.f.cmd(
            self.a,
            "convert_plan",
            mode=mode,
            pair=PAIR,
            quantity=amount,
            want=want,
            **kw,
        )

    def plan_state(self, pid):
        return next(
            x for x in self.f.api("/convert/plans", self.a)["items"] if x["id"] == pid
        )

    @staticmethod
    def accept(q):
        return dict(kind="convert_accept", quote=q["id"], proof=q["proof"])

    def send(self, q, **args):
        return self.f.api(
            "/command",
            args.pop("token", self.a),
            self.accept(q),
            args.pop("nonce", uuid.uuid4().hex),
            **args,
        )

    def audit(self):
        report = self.f.api("/staff/convert/audit", self.admin)
        self.assertEqual(report["mismatches"], 0, report)
        return report

    def test_quotes_require_deposits_available_inventory_fixed_precision_and_owner(
        self,
    ):
        self.quote(want=422)
        self.inventory(want=422)
        self.inventory(want=403, token=self.a)
        self.inventory(want=403, token=self.support)
        self.funded()
        self.f.api("/staff/convert/inventory", self.a, want=403)
        self.f.api("/staff/convert/audit", self.support, want=403)
        self.quote(token=self.admin, want=403)
        self.quote(unit="CNY", want=422)
        for pair in (
            {**PAIR, "to": "USDT"},
            {**PAIR, "from": "CNY"},
            {**PAIR, "payWallet": "merchant_bond"},
        ):
            self.quote(pair=pair, want=422)
        self.quote(".00000001", want=422)
        self.quote("101", want=422)
        self.quote(".1", "to", want=422)
        q = self.quote(".00000001", "to")
        self.assertEqual(
            (q["pay"], q["receive"], q["spreadBps"]), ("0.00002003", "0.00000001", 10)
        )
        self.send(q, token=self.b, want=422)
        self.send(q, device=new_device(), want=401)
        self.send({**q, "proof": q["proof"] + "!"}, want=422)
        self.send({**q, "id": str(uuid.uuid4())}, want=422)
        ack = self.send(q)
        rev = {
            **PAIR,
            "from": "ETH",
            "to": "USDT",
            "payWallet": "spot",
            "receiveWallet": "funding",
        }
        self.send(self.quote("0.00000001", pair=rev))
        self.assertEqual(self.wallet(self.a), Decimal("99.99999995"))
        self.assertEqual(self.wallet(self.a, "spot", "ETH"), 0)
        self.assertEqual((self.audit()["fills"], ack["owner"]), (2, self.uid))

    def test_fill_is_atomic_private_and_consultable_by_the_claimed_agent(self):
        self.funded()
        q = self.quote()
        ack = self.send(q)
        by_id = "/convert/fills/" + ack["id"]
        mine = self.f.api(by_id, self.a)
        all_legs = self.f.api(by_id, self.admin)
        self.assertNotIn("dealer", mine["fill"])
        self.assertEqual([m["free"] for m in mine["movements"]], ["-20", "0.00999"])
        self.assertEqual(
            [m["free"] for m in all_legs["movements"]],
            ["-20", "20", "-0.00999", "0.00999"],
        )
        self.assertEqual(all_legs["fill"]["quotedMs"], q["issuedMs"])
        self.f.api(by_id, self.b, want=404)
        self.f.api(by_id, self.support, want=404)
        self.assertEqual(self.f.api("/convert/history", self.b)["items"], [])
        self.f.api("/convert/history?scope=platform", self.a, want=403)
        self.assertEqual(
            self.f.api("/convert/history?scope=platform", self.admin)["items"][0][
                "fill"
            ],
            ack["id"],
        )
        k = {"type": "convert", "id": ack["id"]}
        item = self.f.api(
            "/tickets/records?type=convert&reference=" + ack["id"], self.a
        )["items"][0]
        self.assertEqual(item["key"], k)
        self.assertEqual(
            self.f.api("/tickets/records?type=convert", self.b)["items"], []
        )
        self.f.api("/tickets/receipt", self.b, k, want=422)
        tid = self.f.cmd(self.a, "ticket", receipt=k, body="请核对这笔闪兑的到账数量")[
            "id"
        ]
        url = "/tickets/" + tid + "/messages"
        self.assertIsNone(self.f.api(url, self.support)["caseReceipt"])
        self.f.cmd(self.support, "claim_ticket", id=tid)
        card = self.f.api(url, self.support)["caseReceipt"]
        self.assertEqual(
            (card["current"]["paidAmount"], card["initial"]["amount"], card["key"]),
            ("20", "0.00999", k),
        )
        self.assertNotIn("dealer", card["current"])
        self.f.cli("audit-support")
        self.audit()

    def test_device_replacement_inflight_quote_and_expiry(self):
        self.funded()
        q = self.quote()
        device = new_device()
        fresh = self.f.api(
            "/login",
            data={**self.creds, **self.f.email_proof("device", self.creds, device)},
            device=device,
        )["token"]
        self.send(q, want=401)
        self.send(q, token=fresh, device=device, want=422)
        form = {"pair": PAIR, "unit": "from", "amount": "10"}
        q = self.f.api("/convert/quote", fresh, form, device=device)
        time.sleep(max(0, (q["expiresMs"] - time.time() * 1000) / 1000) + 0.08)
        self.send(q, token=fresh, device=device, want=422)
        self.assertEqual(self.audit()["fills"], 0)

    def test_racing_two_nodes_quote_replay_and_fenced_late_delivery(self):
        self.funded(".00999")
        self.credit(self.b, "30")
        with second_service(self.f) as peer:
            qs = [self.quote(), self.quote(token=self.b)]
            count = 10
            barrier = Barrier(count)
            nonces = [uuid.uuid4().hex for _ in range(count)]

            def race(i):
                barrier.wait(timeout=8)
                return (peer if i % 2 else self.f).api(
                    "/command",
                    [self.a, self.b][i % 2],
                    self.accept(qs[i % 2]),
                    nonces[i],
                    want=(200, 422),
                )

            with ThreadPoolExecutor(count) as pool:
                rows = list(pool.map(race, range(count)))
            winners = [(i, r) for i, r in enumerate(rows) if "id" in r]
            self.assertEqual((len(winners), len({r["id"] for _, r in winners})), (5, 1))
            i, ack = winners[0]
            token = [self.a, self.b][i % 2]
            body = self.accept(qs[i % 2])
            n = nonces[i]
            self.assertEqual(
                peer.api("/convert/requests/abandon", token, body, n)["item"], ack
            )
            peer.api(
                "/convert/requests/receipt",
                token,
                {**body, "quote": "different"},
                n,
                want=422,
            )
            n = uuid.uuid4().hex
            self.assertEqual(
                peer.api("/convert/requests/receipt", token, body, n)["status"],
                "missing",
            )
            self.assertEqual(
                peer.api("/convert/requests/abandon", token, body, n)["status"],
                "abandoned",
            )
            self.f.api("/command", token, body, n, want=409)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.send(qs[i % 2], token=token)["id"], ack["id"])
        self.assertEqual(self.audit()["fills"], 1)
        self.assertEqual(self.wallet(self.admin, "convert_inventory", "ETH"), 0)

    def test_limit_reservations_fill_at_improvement_and_freeze_releases_original_wallet(
        self,
    ):
        self.funded()
        filled = self.plan("limit", minimum=".009", days=1)
        self.assertEqual(filled["state"], "filled")
        rec = self.f.api("/convert/history?plan=" + filled["id"], self.a)["items"][0]
        self.assertEqual(rec["receive"], "0.00999")
        live = self.plan("limit", minimum=".02", days=3)
        self.assertEqual(
            (live["state"], self.wallet(self.a, field="held")), ("active", 20)
        )
        self.f.cmd(
            self.b,
            "convert_cancel",
            plan=live["id"],
            revision=live["revision"],
            want=404,
        )
        self.f.cmd(self.a, "convert_cancel", plan=live["id"], revision="700", want=422)
        cancelled = self.f.cmd(
            self.a, "convert_cancel", plan=live["id"], revision=live["revision"]
        )
        self.assertEqual((cancelled["state"], self.wallet(self.a)), ("cancelled", 80))
        live = self.plan("limit", "30", minimum=".09", days=7)
        sub = self.plan("recurring", "4", cadence="week", first="next")
        q = self.quote()
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="账户保护演练",
        )
        self.send(q, want=403)
        self.assertEqual(
            [self.plan_state(p["id"])["state"] for p in (live, sub)],
            ["restricted", "restricted"],
        )
        self.assertEqual(
            (self.wallet(self.a), self.wallet(self.a, field="held")), (80, 0)
        )
        self.audit()

    def test_limit_waits_for_inventory_quote_withdrawal_and_expiry(self):
        live = self.plan("limit", minimum=".009", days=1)
        self.assertEqual(live["reason"], "inventory")
        self.funded()
        self.wait_for(lambda: self.plan_state(live["id"])["state"] == "filled")
        q = self.quote()
        self.inventory("0.99001", direction="remove")
        self.send(q, want=422)
        waiting = self.plan("limit", minimum=".2", days=3)
        self.shift(waiting["id"], 4 * DAY)
        self.wait_for(lambda: self.plan_state(waiting["id"])["state"] == "expired")
        self.assertEqual(
            (self.wallet(self.a), self.wallet(self.a, field="held")), (80, 0)
        )
        self.audit()

    def shift(self, pid, ms):
        # Only advance the private fixture's calendar, retaining relative dates and immutable user terms.
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("BEGIN IMMEDIATE")
            trigger = db.execute(
                "SELECT sql FROM sqlite_schema WHERE name='convert_plan_terms'"
            ).fetchone()[0]
            db.execute("DROP TRIGGER convert_plan_terms")
            db.execute(
                "UPDATE convert_plans SET created_ms=created_ms-?, expires_ms=CASE WHEN expires_ms>0 THEN expires_ms-? ELSE 0 END, due_ms=due_ms-?,wake_ms=wake_ms-? WHERE id=?",
                (ms, ms, ms, ms, pid),
            )
            db.execute(trigger)

    def test_recurring_first_now_next_skip_catchup_resume_and_no_duplicate_slot(self):
        plan = self.plan("recurring", "20", cadence="month", first="now")
        self.assertEqual(
            (plan["state"], plan["reason"], plan["cycle"]), ("active", "inventory", 1)
        )
        self.funded()
        over = self.plan("recurring", "200", cadence="day", first="now")
        self.assertEqual((over["state"], over["reason"]), ("paused", "balance"))
        self.credit(self.a, 150)
        resume = self.f.cmd(
            self.a, "convert_resume", plan=over["id"], revision=over["revision"]
        )
        self.assertEqual((resume["state"], self.wallet(self.a)), ("active", 250))
        self.f.cmd(
            self.a,
            "convert_resume",
            plan=over["id"],
            revision=over["revision"],
            want=422,
        )
        instant = self.plan("recurring", "5", cadence="week", first="now")
        self.assertEqual((instant["cycle"], self.wallet(self.a)), (1, 245))
        later = self.plan("recurring", "25", cadence="day", first="next")
        with second_service(self.f):
            self.shift(later["id"], 4 * DAY + 3000)
            self.wait_for(lambda: self.plan_state(later["id"])["cycle"] == 5)
        events = self.f.api("/convert/history?plan=" + later["id"], self.a)["items"]
        self.assertEqual(
            [(e["action"], e["missed"]) for e in events],
            [("filled", 3), ("created", 0)],
        )
        self.assertEqual(
            (self.wallet(self.a), self.wallet(self.a, "spot", "ETH")),
            (220, Decimal("0.014985")),
        )
        self.f.stop()
        self.f.start()
        self.assertEqual(self.audit()["fills"], 2)
        self.assertEqual(
            self.f.api("/convert/plans?limit=1", self.a)["items"][0]["id"], later["id"]
        )

    def test_terms_are_immutable_and_audits_identify_an_inconsistent_schedule(self):
        self.funded()
        plan = self.plan("recurring", "5", cadence="day", first="now")
        with closing(sqlite3.connect(self.f.db)) as db, db:
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute(
                    "UPDATE convert_plans SET quantity=1 WHERE id=?", (plan["id"],)
                )
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute("UPDATE convert_fills SET pay=1")
            db.execute(
                "UPDATE convert_plans SET due_ms=due_ms+1 WHERE id=?", (plan["id"],)
            )
        report = self.f.api("/staff/convert/audit", self.admin)
        self.assertEqual((report["scheduleDifferences"], report["mismatches"]), (1, 1))
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE convert_plans SET due_ms=due_ms-1 WHERE id=?", (plan["id"],)
            )
        self.audit()

    def test_self_protection_cancels_plans_and_separates_c2c_bond_from_convert_holds(
        self,
    ):
        self.funded()
        self.f.cmd(self.a, "merchant_apply")
        self.f.cmd(
            self.admin,
            "merchant_review",
            target=self.uid,
            decision="approved",
            required="20",
            reason="核对测试保证金",
        )
        self.f.cmd(self.a, "merchant_pledge", quantity="20")
        self.f.cmd(
            self.a,
            "ad",
            side="sell",
            price="7",
            quantity="30",
            minimum="1",
            maximum="10",
            methods=["bank"],
            payAccounts={"bank": "本地收款说明"},
        )
        self.plan("limit", "15", minimum="1", days=30)
        self.plan("recurring", "2", cadence="month", first="next")
        report = self.f.api("/c2c/reconciliation", self.admin)["summary"]
        self.assertEqual(
            (
                report["adStock"],
                report["convertHold"],
                report["expectedHold"],
                report["bond"],
                report["mismatches"],
            ),
            ("30", "15", "45", "20", 0),
        )
        device = new_device()
        proof = self.f.email_proof("disable", self.creds, device)
        receipt = self.f.api(
            "/auth/protection",
            data={"purpose": "disable", "email": self.creds["email"], **proof},
            device=device,
        )
        self.assertEqual(
            (receipt["impact"]["convertPlans"], receipt["impact"]["ads"]), (2, 1)
        )
        self.f.api("/convert/plans", self.a, want=401)
        report = self.f.api("/c2c/reconciliation", self.admin)["summary"]
        self.assertEqual(
            (report["expectedHold"], report["bond"], report["mismatches"]),
            ("0", "20", 0),
        )
        self.audit()

    def test_cross_coin_prices_use_each_asset_and_keep_the_wallets_exact(self):
        from native_fixture import NativeFixture

        node = NativeFixture(self.f)
        self.addCleanup(node.close)
        self.funded()
        for net, asset, scale in [
            ("BTC", "BTC", 10**8),
            ("BSC", "BNB", 10**18),
            ("SOL", "SOL", 10**9),
        ]:
            addr = node.assign(self, self.admin, net, "dealer-" + asset)
            tx = node.create(net, addr, scale, auto=False)
            if net == "BTC":
                node.heights[net] += 5
            self.f.verify(self.admin, net, tx)
            self.inventory("1", asset)
        self.send(self.quote("100"))
        amount = "0.04995"
        asset = "ETH"

        def price(symbol):
            return Decimal(str(self.f.prices[symbol]))

        for target in ("BTC", "BNB", "SOL"):
            pair = {**PAIR, "from": asset, "to": target, "payWallet": "spot"}
            exact = (
                Decimal(amount) * price(asset) * Decimal(".999") / price(target)
            ).quantize(Decimal(".00000001"), rounding=ROUND_DOWN)
            q = self.quote(amount, pair=pair)
            self.assertEqual(Decimal(q["receive"]), exact)
            self.send(q)
            self.assertEqual(self.wallet(self.a, "spot", target), exact)
            self.assertEqual(self.wallet(self.a, "spot", asset), 0)
            amount = q["receive"]
            asset = target
        self.assertEqual(self.audit()["fills"], 4)

    def test_old_marks_do_not_execute_and_owner_cap_frees_one_slot_on_cancel(self):
        self.funded()
        self.f.stop()
        old = int(time.time() * 1000) - 130000
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DELETE FROM spot_reference_samples WHERE symbol='ETH'")
            db.execute(
                "INSERT INTO spot_reference_samples VALUES('ETH',?,?)", (old, 2000 * 10**8)
            )
        self.f.mark_times["ETH"] = old
        self.f.start()
        self.quote(want=503)
        waiting = self.plan("limit", minimum=".009", days=1)
        skipped = self.plan("recurring", cadence="week", first="now")
        self.assertEqual(
            (waiting["reason"], skipped["reason"]), ("stale_price", "stale_price")
        )
        self.assertEqual(self.wallet(self.a, field="held"), 20)
        self.f.mark_times.pop("ETH")
        self.wait_for(lambda: self.plan_state(waiting["id"])["state"] == "filled")
        for _ in range(31):
            self.plan("recurring", cadence="month", first="next")
        self.plan("recurring", cadence="month", first="next", want=422)
        self.f.cmd(
            self.a, "convert_cancel", plan=skipped["id"], revision=skipped["revision"]
        )
        extra = self.plan("recurring", cadence="month", first="next")
        self.assertEqual(extra["state"], "active")
        self.assertEqual(self.audit()["fills"], 1)

    def test_startup_and_archive_reject_a_partial_ledger_on_an_isolated_copy(self):
        from test_ledger_recovery import command

        self.funded()
        self.send(self.quote())
        damaged = self.f.path / "partial.sqlite3"
        with (
            closing(sqlite3.connect(self.f.db)) as src,
            closing(sqlite3.connect(damaged)) as cp,
        ):
            src.backup(cp)
            cp.execute("DROP TABLE convert_events")
        self.assertIn(
            "闪兑账本结构不完整", command(self.f, "init-staff", db=damaged, ok=False)
        )
        self.assertIn(
            "闪兑账本结构不完整", command(self.f, "audit-convert", db=damaged, ok=False)
        )
        self.assertEqual(self.audit()["fills"], 1)
