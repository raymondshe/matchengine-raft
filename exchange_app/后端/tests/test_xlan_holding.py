"""A per-fill holding floor for XLAN, backed by real matched orders on disposable ledgers."""

import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing

import test_vip as vip
import test_xlan_limits as limits
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_platform import PlatformCase


class HoldingRules(PlatformCase):
    setUpClass = classmethod(lambda cls: None)
    setUp = limits.XlanLimits.setUp
    trader = limits.XlanLimits.trader
    policy = limits.XlanLimits.policy
    publish = limits.XlanLimits.publish
    choose = limits.XlanLimits.choose
    page = limits.XlanLimits.page
    apply = limits.XlanLimits.apply
    prepare = limits.XlanLimits.prepare
    sql = limits.XlanLimits.sql
    preview = limits.XlanLimits.preview
    act = limits.XlanLimits.act
    post = limits.XlanLimits.post
    audit_fees = limits.XlanLimits.audit_fees
    check = limits.XlanLimits.check
    buy = vip.Rewards.buy
    start = vip.Rewards.start
    enable = vip.Rewards.enable

    def data(self):
        return self.page(self.b)

    def estimate(self):
        return self.f.api(
            "/fees/xlan/preview",
            self.b,
            dict(
                market="spot", symbol="ETH", side="buy", maker="0.00005", taker="0.0001"
            ),
        )

    def test_holdings_include_locked_pool_tokens_and_earning_restarts_at_floor(self):
        self.start()
        self.enable()
        self.buy(".6")
        self.credit(self.admin, 100)
        self.pool = self.post(self.preview())["pool"]
        self.act(self.b, "stake", amount=".02")
        prior = self.data()
        self.assertEqual(
            (prior["total"], prior["available"], prior["locked"]),
            ("0.06", "0.04", "0.02"),
        )
        self.apply(holdingRule="follow")
        expected = {
            "rule": "follow",
            "floor": "0.05",
            "locked": "0.02",
            "free": "0.04",
            "reserve": "0",
            "keepFree": "0.03",
        }
        info = self.data()
        self.assertEqual(info["holdingLevels"], ["0.05", "0.5", "5", "50", "250"])
        self.assertEqual(info["budget"]["holding"], expected)
        quote = self.estimate()
        self.assertEqual((quote["holding"], quote["spendable"]), (expected, "0.01"))
        self.buy(".1")
        item = self.data()["items"][0]
        self.assertEqual(item["budget"]["holding"], expected)
        self.assertEqual(
            (item["delta"], item["refund"], item["limitedBy"]),
            ("-0.01", "0.000005", "holding"),
        )
        self.assertEqual({k: item[k] for k in quote["taker"]}, quote["taker"])
        self.assertEqual(self.data()["total"], "0.05")
        self.assertEqual(self.data()["budget"]["spendable"], "0")
        self.assertEqual(self.f.api("/fees/vip/level", self.b)["progress"]["level"], 1)
        self.act(self.b, "redeem", amount=".02")
        self.assertEqual(self.data()["budget"]["spendable"], "0")
        self.buy(".1")
        self.assertEqual(
            (self.data()["total"], self.data()["items"][0]["state"]), ("0.06", "earned")
        )
        self.assertEqual(self.data()["items"][1], item)
        self.check()

    def test_daily_limit_and_reserve_do_not_stack_with_locked_units(self):
        self.start()
        self.buy(".6")
        self.credit(self.admin, 100)
        self.pool = self.post(self.preview())["pool"]
        self.act(self.b, "stake", amount=".02")
        self.apply(holdingRule="vip1", reserve=".035", dailyLimit=".003")
        self.assertEqual(self.data()["budget"]["spendable"], "0.003")
        self.buy(".1")
        t = self.data()["items"][0]
        self.assertEqual((t["limitedBy"], t["delta"]), ("daily", "-0.003"))
        self.apply(holdingRule="vip1", reserve=".035", dailyLimit=".02")
        self.assertEqual(self.data()["budget"]["spendable"], "0.002")
        self.buy(".1")
        self.assertEqual(self.data()["items"][0]["limitedBy"], "reserve")
        self.assertEqual(self.data()["total"], "0.055")
        self.apply(holdingRule="vip1", reserve=".01")
        self.assertEqual(self.data()["budget"]["spendable"], "0.005")
        self.check()

    def test_both_floors_exceed_free_while_a_higher_tier_is_selected(self):
        self.start()
        self.buy(".6")
        self.credit(self.admin, 100)
        self.pool = self.post(self.preview())["pool"]
        self.act(self.b, "stake", amount=".02")
        self.apply(holdingRule="vip2", reserve=".08")
        row = self.estimate()["taker"]
        self.assertEqual(row["limitedBy"], "holding")
        self.buy(".1")
        x = self.data()["items"][0]
        self.assertEqual({k: x[k] for k in row}, row)
        self.assertEqual(x["budget"]["holding"]["keepFree"], "0.04")
        self.assertEqual(x["balanceAfter"], "0.07")
        self.apply(holdingRule="vip2", reserve=".5")
        self.assertEqual(self.estimate()["taker"]["limitedBy"], "reserve")
        self.check()

    def test_older_clients_and_unrecognized_rules_never_disable_the_guard(self):
        self.start()
        r = self.apply(holdingRule="vip2")
        self.apply(want=422)
        self.choose(self.b, "earn", want=422)
        for bad in ["vip0", " vip1", "vip6", None, True, ".05", 123, "auto"]:
            self.apply(holdingRule=bad, want=422)
        self.apply(holdingRule="off", extra=True, want=422)
        self.apply(holdingRule="off", expected="0", want=422)
        self.f.cmd(
            self.agent, "set_xlan_rules", expected="0", holdingRule="vip3", want=422
        )
        self.assertEqual(self.data()["revision"], r["revision"])
        self.buy(".1")
        self.buy(".1")
        self.assertEqual(self.data()["total"], "0.02")
        self.assertEqual(self.data()["budget"]["holding"]["keepFree"], "0.02")
        self.apply(holdingRule="off")
        self.assertNotIn("holding", self.data()["budget"])
        self.buy(".1")
        self.assertEqual(self.data()["total"], "0")
        self.assertEqual(self.data()["items"][0]["delta"], "-0.02")
        self.check()

    def test_same_order_split_across_threshold_is_evaluated_per_fill(self):
        self.start()
        self.enable()
        self.apply(holdingRule="vip1")
        for size in [".5", ".1", ".1"]:
            self.order(self.s, "sell", size, 2000)
        oid = self.order(self.b, "buy", ".7", 2000)["id"]
        items = self.page(self.b, "?reference=" + oid)["items"]
        self.assertEqual([x["delta"] for x in items], ["-0.01", "0.01", "0.05"])
        self.assertEqual([x["balanceAfter"] for x in items], ["0.05", "0.06", "0.05"])
        self.assertEqual(self.data()["budget"]["used"], "0.01")
        self.check()

    def test_auto_follow_changes_at_entry_and_bnb_keeps_priority(self):
        self.start()
        self.buy(".5")
        self.apply(holdingRule="follow")
        self.f.cmd(self.b, "set_bnb_fee", enabled=True, expected="0")
        self.buy(".1")
        self.assertEqual(
            (self.data()["items"][0]["state"], self.data()["total"]), ("bnb", "0.05")
        )
        self.assertEqual(self.data()["budget"]["holding"]["floor"], "0.05")
        self.check()

    def test_resting_order_new_setting_and_cross_market_consumption(self):
        self.start()
        self.buy(".7")
        self.move(self.b, "futures", 100, source="spot")
        self.move(self.b, "margin:ETH", 300, source="spot")
        self.publish(200, 500, "perp", "SOL")
        maker, _ = self.trader("other-side", 200, wallet="futures")
        self.order(self.b, "buy", 1, 100, sym="SOL", venue="perp", leverage=5)
        self.apply(holdingRule="follow", perp="auto", margin="auto")
        self.order(maker, "sell", 1, 100, sym="SOL", venue="perp", leverage=5)
        self.assertEqual(self.data()["items"][0]["delta"], "-0.004")
        self.buy(".1", wallet="margin")
        info = self.data()
        self.assertEqual(info["items"][0]["wallet"], "margin:ETH")
        self.assertEqual((info["items"][0]["delta"], info["total"]), ("-0.016", "0.05"))
        self.assertEqual(info["budget"]["used"], "0.02")
        self.check()
        self.f.cli("audit-funding")

    def test_service_card_redaction_admin_receipts_and_restart(self):
        self.start()
        self.buy(".6")
        self.apply(holdingRule="vip1")
        self.buy(".1")
        r = self.data()["items"][0]
        ref = {"type": "xlan", "id": r["id"]}
        tid = self.f.cmd(self.b, "ticket", receipt=ref, body="核对持币保护")["id"]
        self.f.cmd(self.agent, "claim_ticket", id=tid)
        path = "/tickets/" + tid + "/messages"
        receipt = self.f.api(path, self.agent)["caseReceipt"]["current"]
        self.assertEqual(receipt["limitedBy"], "holding")
        self.assertTrue(
            {
                "budget",
                "holding",
                "balanceAfter",
                "locked",
                "available",
                "holdingRule",
                "reserve",
            }.isdisjoint(receipt)
        )
        self.f.api("/fees/xlan/admin", self.agent, want=403)
        self.assertEqual(
            self.page(self.admin, "/admin?owner=" + self.uid)["items"][0]["budget"],
            r["budget"],
        )
        self.f.stop()
        self.f.start()
        self.assertEqual(self.data()["items"][0], r)
        self.assertEqual(
            self.f.api(path, self.agent)["caseReceipt"]["initial"], receipt
        )
        self.check()

    def test_concurrent_edits_and_replay_at_one_revision(self):
        self.start()
        seq = self.data()["revision"]

        def send(s, rule, nonce):
            return s.api(
                "/command",
                self.b,
                dict(
                    kind="set_xlan_rules",
                    expected=seq,
                    holdingRule=rule,
                    spot="auto",
                    margin="off",
                    perp="off",
                    reserve="0",
                    dailyLimit=None,
                ),
                nonce,
                want=(200, 422),
            )

        ids = [uuid.uuid4().hex, uuid.uuid4().hex]
        with second_service(self.f) as peer, ThreadPoolExecutor(4) as pool:
            results = list(
                pool.map(
                    lambda i: send(
                        peer if i < 2 else self.f, ["vip1", "follow"][i % 2], ids[i % 2]
                    ),
                    range(4),
                )
            )
        self.assertEqual(sum("revision" in x for x in results), 2)
        self.assertEqual(results[0], results[2])
        self.assertEqual(results[1], results[3])
        self.assertEqual(len(self.data()["changes"]["items"]), 2)
        self.check()

    def test_two_services_cannot_spend_the_same_surplus(self):
        self.start()
        self.buy(".6")
        self.apply(holdingRule="follow")
        self.order(self.s, "sell", ".2", 2000)
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:

            def take(s):
                return s.cmd(
                    self.b,
                    "order",
                    symbol="ETH",
                    venue="spot",
                    type="limit",
                    price="2000",
                    quantity=".1",
                    side="buy",
                )

            self.assertEqual(
                [i["filled"] for i in pool.map(take, [self.f, peer])], ["0.1", "0.1"]
            )
        p = self.data()
        self.assertEqual(p["spent"], "0.01")
        self.assertEqual([i["delta"] for i in p["items"]], ["0.01", "-0.01", "0.06"])
        self.assertEqual(
            [i["limitedBy"] for i in p["items"][:2]], ["holding", "holding"]
        )
        self.assertEqual(p["total"], "0.06")
        self.check()

    def test_recovered_device_cannot_relax_follow_or_fixed_targets(self):
        from run_account_protection import advance_fixture_clock

        self.b, self.uid, creds = self.user("holding-recovery")
        prior = self.apply(holdingRule="follow")
        device = uuid.uuid4().hex + uuid.uuid4().hex

        def verify(action):
            return dict(
                purpose=action,
                email=creds["email"],
                **self.f.email_proof(action, creds, device),
            )

        self.f.api("/auth/protection", data=verify("disable"), device=device)
        advance_fixture_clock(self.f, self.uid)
        password = uuid.uuid4().hex
        self.f.api(
            "/auth/protection",
            data=dict(
                verify("restore"), password=password, deviceLabel="持币保护测试设备"
            ),
            device=device,
        )
        restored = self.f.api(
            "/login", data=dict(creds, password=password), device=device
        )["token"]

        def edit(rule, want=422, mode="auto"):
            body = dict(
                kind="set_xlan_rules",
                expected=prior["revision"],
                holdingRule=rule,
                spot=mode,
                margin="earn",
                perp="off",
                reserve="0",
                dailyLimit=None,
            )
            return self.f.api(
                "/command", restored, body, uuid.uuid4().hex, device=device, want=want
            )

        edit("off")
        edit("vip1")
        prior = edit("vip5", 200)
        edit("vip4")
        edit("follow")
        prior = edit("off", 200, "earn")
        edit("vip5")
        self.check()

    def test_bad_floor_or_protection_boundary_detected_offline(self):
        self.start()
        self.buy(".6")
        self.apply(holdingRule="vip1")
        self.buy(".1")
        self.check()
        self.f.stop()
        for i, edit in enumerate(
            [
                "UPDATE xlan_settlements SET holding_floor=0",
                "UPDATE xlan_preferences SET holding_rule='follow' WHERE holding_rule='vip1'",
                "UPDATE xlan_holding_start SET settlements=1",
            ]
        ):
            path = self.f.path / f"damaged-{i}.sqlite3"
            trigger = (
                "xlan_lock_settlements",
                "xlan_lock_preferences",
                "xlan_holding_lock",
            )[i]
            with (
                closing(sqlite3.connect(self.f.db)) as original,
                closing(sqlite3.connect(path)) as db,
                db,
            ):
                original.backup(db)
                with self.assertRaises(sqlite3.IntegrityError):
                    db.execute(edit)
                db.rollback()
                source = db.execute(
                    "SELECT sql FROM sqlite_schema WHERE name=?", (trigger,)
                ).fetchone()[0]
                db.execute("DROP TRIGGER " + trigger)
                db.execute(edit)
                db.execute(source)
            for op in ["audit-trade-fees", "audit-wallets"]:
                command(self.f, op, db=path, ok=False)
