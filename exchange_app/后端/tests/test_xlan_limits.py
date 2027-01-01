"""Exercise XLAN controls on real fills against disposable Rust services."""

import uuid
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal as D

import test_launchpool as launch
from test_c2c_incoming import second_service
from test_platform import PlatformCase


class XlanLimits(PlatformCase):
    setUpClass = classmethod(lambda cls: None)
    setUp = launch.Pools.setUp
    trader = launch.Pools.trader
    policy = launch.Pools.policy
    publish = launch.Pools.publish
    match = launch.Pools.match
    choose = launch.Pools.choose
    page = launch.Pools.page
    sql = launch.Pools.sql
    spot = launch.Pools.spot
    audit_fees = launch.Pools.audit_fees
    prepare = launch.Pools.prepare
    post = launch.Pools.post
    preview = launch.Pools.preview
    act = launch.Pools.act

    def apply(self, who=None, **kw):
        owner = who or self.b
        body = dict(
            spot="auto",
            margin="earn",
            perp="off",
            reserve="0",
            dailyLimit=None,
            expected=self.page(owner)["revision"],
        )
        return self.f.cmd(owner, "set_xlan_rules", **{**body, **kw})

    def check(self):
        self.f.cli("audit-wallets")
        self.f.cli("audit-support")
        return self.audit_fees()["xlan"]

    def test_cross_market_budget_bnb_and_change_at_fill(self):
        self.spot()
        self.apply(spot="earn")
        self.match()
        self.match()
        self.move(self.b, "margin:ETH", 300, source="spot")
        self.move(self.b, "futures", 100, source="spot")
        self.publish(200, 500, "perp", "SOL")
        maker, _ = self.trader("limits-short", 200, wallet="futures")
        self.order(self.b, "buy", 1, 100, sym="SOL", venue="perp", leverage=5)
        self.apply(spot="off", perp="auto", dailyLimit=".005")
        self.order(maker, "sell", 1, 100, sym="SOL", venue="perp", leverage=5)
        p = self.page(self.b)
        self.assertEqual(
            (p["items"][0]["refund"], p["budget"]["used"], p["budget"]["remaining"]),
            ("0.004", "0.004", "0.001"),
        )
        silent = self.match()
        self.assertEqual(self.page(self.b, "?reference=" + silent)["items"], [])
        self.apply(margin="auto", dailyLimit=".005")
        mid = self.match(wallet="margin")
        receipt = self.page(self.b, "?reference=" + mid)["items"][0]
        self.assertEqual(
            (
                receipt["mode"],
                receipt["delta"],
                receipt["refund"],
                receipt["limitedBy"],
            ),
            ("auto", "-0.001", "0.0000005", "daily"),
        )
        self.assertEqual(receipt["budget"]["usedBefore"], "0.004")
        self.apply(spot="off", dailyLimit=".002")
        self.apply(dailyLimit=".005")
        self.match()
        p = self.page(self.b)
        self.assertEqual(
            (
                p["items"][0]["state"],
                p["items"][0]["limitedBy"],
                p["budget"]["spendable"],
            ),
            ("earned", "daily", "0"),
        )
        self.f.cmd(self.b, "set_bnb_fee", enabled=True, expected="0")
        self.match()
        p = self.page(self.b)
        self.assertEqual(
            (p["items"][0]["state"], p["items"][0]["limitedBy"], p["budget"]["used"]),
            ("bnb", None, "0.005"),
        )
        self.assertEqual(self.check()["entries"], 6)

    def test_pledge_free_reserve_and_private_ticket_proof(self):
        self.prepare(cap=".009")
        self.act(self.b, "stake", amount=".005")
        v = self.apply(reserve=".003", dailyLimit=".01")
        self.match()
        p = self.page(self.b)
        self.assertEqual(
            (p["available"], p["locked"], p["budget"]["used"]),
            ("0.003", "0.005", "0.002"),
        )
        item = p["items"][0]
        self.assertEqual(
            (item["budget"]["freeBefore"], item["limitedBy"], item["rulesRevision"]),
            ("0.005", "reserve", v["revision"]),
        )
        ref = dict(type="xlan", id=item["id"])
        card = self.f.api("/tickets/receipt", self.b, ref)["current"]
        self.assertEqual(card["limitedBy"], "reserve")
        self.assertTrue(
            {"budget", "balanceAfter", "available", "dailyLimit", "reserve"}.isdisjoint(
                card
            )
        )
        tid = self.f.cmd(self.b, "ticket", receipt=ref, body="请帮我核对抵扣")["id"]
        self.f.cmd(self.agent, "claim_ticket", id=tid)
        self.assertEqual(
            self.f.api("/tickets/" + tid + "/messages", self.agent)["caseReceipt"][
                "initial"
            ],
            card,
        )
        self.apply(reserve="0", dailyLimit=None)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.page(self.b)["items"][0], item)
        self.match()
        self.assertEqual(self.page(self.b)["available"], "0")
        self.assertEqual(self.page(self.b)["locked"], "0.005")
        self.check()

    def test_two_writers_at_daily_boundary(self):
        self.spot()
        self.choose(self.s, "earn")
        self.match()
        self.match()
        self.apply(self.s, dailyLimit="0.00600001")
        self.order(self.s, "sell", ".2", 2000)
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:

            def buy(service):
                return service.cmd(
                    self.b,
                    "order",
                    venue="spot",
                    symbol="ETH",
                    type="limit",
                    side="buy",
                    quantity=".1",
                    price="2000",
                )

            for result in pool.map(buy, [peer, self.f]):
                self.assertEqual(result["filled"], "0.1")
        p = self.page(self.s)
        self.assertEqual(p["budget"]["remaining"], "0")
        self.assertEqual(p["spent"], "0.00600001")
        self.assertEqual(sum(D(x["refund"]) for x in p["items"]), D(".00600001"))
        self.assertEqual(p["items"][0]["limitedBy"], "daily")
        self.assertEqual(self.check()["entries"], 4)

    def test_bad_requests_idempotency_revision_history_and_roles(self):
        self.spot()
        for who in [self.agent, self.admin]:
            self.f.cmd(who, "set_xlan_rules", expected="0", want=422)
        self.f.api("/fees/xlan/admin?owner=" + self.uid, self.agent, want=403)
        for bad in [
            {"reserve": "-1"},
            {"dailyLimit": 0},
            {"dailyLimit": "0"},
            {"dailyLimit": "1.000000001"},
            {"reserve": "100000001"},
            {"margin": "abc"},
            {"perp": None},
            {"spot": "AUTO"},
            {"reserve": "1e3"},
        ]:
            self.apply(want=422, **bad)
        self.f.cmd(
            self.b,
            "set_xlan_rules",
            spot="auto",
            perp="off",
            margin="off",
            reserve="0",
            expected="0",
            want=422,
        )
        nonce = uuid.uuid4().hex
        with ThreadPoolExecutor(3) as pool:
            results = list(
                pool.map(
                    lambda _: self.apply(nonce=nonce, expected="0", reserve=".01"),
                    range(3),
                )
            )
        self.assertEqual(len({v["revision"] for v in results}), 1)
        self.apply(expected="0", want=422)
        self.choose(self.b, "off", want=422)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="冻结测试",
        )
        self.apply(want=403)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=False,
            reason="解除冻结",
        )
        for n in range(1, 12):
            self.apply(reserve=str(n))
        self.apply(reserve="11")
        p = self.page(self.b)
        changes = p["changes"]
        self.assertEqual(len(changes["items"]), 10)
        self.assertEqual(
            self.page(self.admin, "/admin?owner=" + self.uid)["changes"], changes
        )
        self.assertNotIn("changes", self.page(self.admin, "/admin"))
        self.assertEqual(self.page(self.s)["changes"]["items"], [])
        self.apply(spot="off", margin="off")
        older = self.page(self.b, "?changesBefore=" + changes["next"])["changes"]
        self.assertEqual([r["reserve"] for r in older["items"]], ["1", "0.01"])
        self.assertIsNone(older["next"])
        self.choose(self.b, "earn")
        self.check()

    def test_tamper_detected_in_both_audits(self):
        self.spot()
        self.apply(dailyLimit=".002")
        self.match()
        self.match()
        self.check()
        for table, trigger, column in [
            ("xlan_settlements", "xlan_lock_settlements", "spent_after"),
            ("xlan_preferences", "xlan_lock_preferences", "daily_limit"),
        ]:
            self.sql("DROP TRIGGER " + trigger)
            q = "UPDATE " + table + " SET " + column + "=" + column
            self.sql(q + "+1")
            self.assertGreater(
                self.f.api("/fees/audit", self.admin)["xlan"]["mismatches"], 0
            )
            self.assertGreater(
                self.f.api("/staff/ledger/audit", self.admin)["mismatches"], 0
            )
            self.sql(q + "-1")
        self.check()

    # The preview carries no trading authority. Its two scenarios must not debit either account.
    def test_read_only_preview_matches_fill_and_respects_bnb_and_off(self):
        self.spot()
        self.apply(dailyLimit=".003")
        self.match()
        path = "/fees/xlan/preview"
        payload = dict(
            market="spot", symbol="ETH", side="buy", maker="0.00005", taker="0.0001"
        )
        self.f.api(path, None, payload, want=401)
        self.f.api(path, self.admin, payload, want=422)
        for bad in [
            dict(owner=self.uid),
            dict(taker="0.123456789"),
            dict(symbol="XLAN"),
            dict(market="cross"),
            dict(maker="-1"),
            dict(maker="0", taker="0"),
        ]:
            self.f.api(path, self.b, {**payload, **bad}, want=422)
        before = self.page(self.b)
        q = self.f.api(path, self.b, payload)
        self.assertEqual(
            (q["asset"], q["rate"], q["spendable"]), ("ETH", "2000", "0.003")
        )
        self.assertEqual(q["taker"]["refund"], "0.0000015")
        self.assertEqual(q["maker"]["limitedBy"], "daily")
        self.assertEqual(
            self.f.api(path, self.b, dict(payload, market="margin"))["maker"]["state"],
            "earned",
        )
        self.assertIsNone(
            self.f.api(path, self.b, dict(payload, market="perp"))["taker"]
        )
        self.assertEqual(self.page(self.b)["items"], before["items"])
        self.match()
        item = self.page(self.b)["items"][0]
        self.assertEqual({k: item[k] for k in q["taker"]}, q["taker"])
        self.assertEqual(self.f.api(path, self.b, payload)["taker"]["state"], "earned")
        self.f.cmd(self.b, "set_bnb_fee", enabled=True, expected="0")
        self.assertEqual(self.f.api(path, self.b, payload)["taker"]["state"], "bnb")
        self.check()

    def test_restore_allows_stricter_controls_and_blocks_expansion(self):
        from run_account_protection import advance_fixture_clock

        self.b, self.uid, creds = self.user("limits-recovery")
        prior = self.apply(dailyLimit=".005", reserve=".01")
        device = uuid.uuid4().hex + uuid.uuid4().hex

        def proof(purpose):
            return dict(
                purpose=purpose,
                email=creds["email"],
                **self.f.email_proof(purpose, creds, device),
            )

        self.f.api("/auth/protection", data=proof("disable"), device=device)
        advance_fixture_clock(self.f, self.uid)
        password = uuid.uuid4().hex
        self.f.api(
            "/auth/protection",
            data=dict(proof("restore"), password=password, deviceLabel="测试新设备"),
            device=device,
        )
        token = self.f.api(
            "/login", data=dict(creds, password=password), device=device
        )["token"]

        def edit(want=422, **fields):
            body = dict(
                kind="set_xlan_rules",
                expected=prior["revision"],
                spot="auto",
                perp="off",
                margin="earn",
                dailyLimit=".005",
                reserve=".01",
            )
            return self.f.api(
                "/command",
                token,
                {**body, **fields},
                uuid.uuid4().hex,
                device=device,
                want=want,
            )

        edit(perp="auto")
        edit(reserve="0")
        edit(dailyLimit=None)
        edit(dailyLimit=".00500001")
        prior = edit(want=200, dailyLimit=".004")
        edit(want=200, spot="off", margin="off", reserve="0", dailyLimit=None)
        self.check()
