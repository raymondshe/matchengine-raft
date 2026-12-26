"""Real HTTP matching, XLAN locks, pre-funded rewards and independent recovery."""

import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from decimal import Decimal as D
from urllib.parse import urlencode

import test_xlan as credits
from fixture import Instance
from test_c2c_incoming import second_service
from test_ledger_recovery import command as inspect_copy
from test_platform import PlatformCase

BASE = "/launchpool"


def body(q):
    return dict(
        kind="launch_" + q["terms"]["action"], stamp=q["stamp"], terms=q["terms"]
    )


class Pools(PlatformCase):
    setUpClass = classmethod(lambda cls: None)
    setUp = credits.PlatformCredits.setUp
    trader = credits.PlatformCredits.trader
    policy = credits.PlatformCredits.policy
    publish = credits.PlatformCredits.publish
    match = credits.PlatformCredits.match
    choose = credits.PlatformCredits.choose
    page = credits.PlatformCredits.page
    sql = credits.PlatformCredits.sql
    spot = credits.PlatformCredits.spot
    audit_fees = credits.PlatformCredits.audit_fees

    def preview(self, who=None, action="publish", want=200, **fields):
        args = (
            dict(asset="USDT", budget="10", cap="1", minutes=30)
            if action == "publish"
            else {"pool": self.pool}
        )
        if action in ("stake", "redeem"):
            args["amount"] = ".005"
        return self.f.api(
            BASE + "/preview",
            who or self.admin,
            dict(action=action, **{**args, **fields}),
            want=want,
        )

    def post(self, q, who=None, nonce=None, server=None, want=200):
        return (server or self.f).api(
            "/command", who or self.admin, body(q), nonce or uuid.uuid4().hex, want=want
        )

    def act(self, who, action, **kw):
        return self.post(self.preview(who, action, **kw), who)

    def events(self, t, **kw):
        return self.f.api(BASE + "/events?" + urlencode(kw), t)

    def view(self, t=None, **kw):
        return self.f.api(BASE + "?" + urlencode(kw), t or self.b)

    def audit(self, count):
        r = self.f.api("/staff/ledger/audit", self.admin)
        self.assertEqual((r["mismatches"], r["launchEvents"]), (0, count), r)
        self.audit_fees()
        for cmd in ("audit-wallets", "audit-trade-fees", "audit-support"):
            self.f.cli(cmd)

    def prepare(self, **kw):
        self.spot()
        self.credit(self.admin, 100)
        self.choose(self.b, "earn")
        self.choose(self.s, "earn")
        self.match()
        self.pool = self.post(self.preview(**kw))["pool"]

    def test_subscribe_transfer_between_free_held_redeem_and_burn(self):
        self.prepare(cap=".009")
        self.assertEqual(self.wallet(self.admin), 90)
        self.assertEqual(self.wallet(self.admin, "launch_pool"), 10)
        self.assertEqual(self.view()["available"], "0.01")
        self.preview(self.b, "stake", amount=".01", want=422)
        receipt = self.act(self.b, "stake", amount=".008")
        self.assertEqual(receipt["position"], "0.008")
        self.assertEqual(self.wallet(self.b, asset="XLAN"), D(".002"))
        self.assertEqual(self.wallet(self.b, asset="XLAN", field="held"), D(".008"))
        item = self.f.api("/wallets/reserves?wallet=funding&asset=XLAN", self.b)
        self.assertEqual(
            (item["count"], item["explained"], item["items"][0]["source"]),
            (1, "0.008", "launch"),
        )
        self.assertEqual(self.page(self.b)["total"], "0.01")
        self.f.cmd(self.admin, "set_vip_program", active=True, version=1, expected="0")
        self.choose(self.b, "auto")
        self.match()
        x = self.page(self.b)
        self.assertEqual(
            (x["available"], x["locked"], x["total"], x["items"][0]["delta"]),
            ("0", "0.008", "0.008", "-0.002"),
        )
        self.assertEqual(
            self.sql(
                "SELECT xlan FROM vip_entries WHERE uid=? ORDER BY fill_seq DESC LIMIT 1",
                (self.uid,),
            ),
            [(1000000,)],
        )
        self.match()
        self.assertEqual(self.page(self.b)["available"], "0.01")
        self.assertEqual(self.page(self.b)["total"], "0.018")
        drop = self.f.api(
            "/xlan/drops/preview",
            self.admin,
            dict(asset="USDT", budget="3", cap="1", hours=1),
        )
        self.assertEqual(drop["terms"]["holders"], 2)
        self.act(self.b, "redeem", amount=".003")
        self.assertEqual(self.view()["items"][0]["mine"]["position"], "0.005")
        self.act(self.b, "redeem", amount=".005")
        p = self.view()
        self.assertEqual((p["available"], p["locked"]), ("0.018", "0"))
        self.assertGreater(int(p["items"][0]["mine"]["weight"]), 0)
        self.assertEqual(p["items"][0]["mine"]["estimate"], "10")
        self.audit(4)

    def test_pause_stale_quote_duplicate_admission_and_late_fence(self):
        self.prepare()
        q = self.preview(self.b, "stake")
        nonce = uuid.uuid4().hex
        self.assertEqual(
            self.f.api(BASE + "/resolve", self.b, body(q), nonce)["status"], "abandoned"
        )
        self.post(q, self.b, nonce, want=409)
        pending = self.preview(self.b, "stake")
        self.act(self.admin, "pause")
        self.preview(self.b, "stake", want=422)
        self.act(self.admin, "resume")
        self.post(pending, self.b, want=422)
        nonce = uuid.uuid4().hex
        q = self.preview(self.b, "stake")
        with second_service(self.f) as other, ThreadPoolExecutor(6) as pool:
            copies = list(
                pool.map(
                    lambda n: self.post(q, self.b, nonce, [self.f, other][n % 2]),
                    range(6),
                )
            )
        self.assertTrue(all(c == copies[0] for c in copies))
        self.assertEqual(
            self.f.api(BASE + "/resolve", self.b, body(q), nonce)["item"], copies[0]
        )
        self.post(q, self.b, want=422)
        q = self.preview(self.b, "redeem")
        self.act(self.admin, "pause")
        self.post(q, self.b, want=422)
        self.act(self.b, "redeem")
        self.assertEqual(self.view()["available"], "0.01")
        self.audit(6)

    def test_command_tampering_wrong_owner_bad_amount_and_freeze(self):
        self.prepare()
        self.f.api(BASE, want=401)
        self.f.api(BASE + "?scope=platform", self.agent, want=403)
        self.f.api(BASE + "?scope=platform", self.b, want=403)
        self.f.api(BASE + "?uid=" + self.sid, self.b, want=422)
        self.preview(self.b, "publish", want=403)
        self.preview(self.admin, "publish", want=422)
        for fields in [
            dict(asset="XLAN"),
            dict(minutes=0),
            dict(cap="0"),
            dict(budget="1.123456789"),
            dict(asset="ETH"),
            dict(admin=True),
        ]:
            self.preview(want=422, **fields)
        for amount in ["-0.1", "0", "0.000000001", "0.010001", "abc"]:
            self.preview(self.b, "stake", amount=amount, want=422)
        self.preview(self.b, "redeem", want=422)
        q = self.preview(self.b, "stake")
        for changes in [
            dict(amount="0.001"),
            dict(owner=self.sid),
            dict(expiresMs=q["terms"]["expiresMs"] + 1),
            dict(remaining="0"),
        ]:
            copy = deepcopy(q)
            copy["terms"].update(changes)
            self.post(copy, self.b, want=422)
        self.post(q, self.s, want=422)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="奖励池冻结测试",
        )
        self.post(q, self.b, want=403)
        self.preview(self.b, "stake", want=403)
        self.assertEqual(self.wallet(self.b, asset="XLAN"), D(".01"))
        self.audit(1)

    def test_receipt_pagination_support_privacy_and_sql_rollback(self):
        self.prepare()
        q = self.preview(self.b, "stake")
        self.sql(
            "CREATE TRIGGER fail BEFORE INSERT ON launch_events BEGIN SELECT RAISE(ABORT,'test'); END"
        )
        self.post(q, self.b, want=500)
        self.assertEqual(self.view()["locked"], "0")
        self.sql("DROP TRIGGER fail")
        r = self.post(q, self.b)
        self.act(self.s, "stake")
        self.act(self.b, "redeem", amount=".001")
        page = self.events(self.b, limit=1)
        self.assertEqual(page["items"][0]["action"], "redeem")
        self.assertEqual(self.events(self.b, before=page["next"])["items"], [r])
        self.assertEqual(self.events(self.s, reference=r["id"])["items"], [])
        self.assertEqual(
            self.events(self.admin, scope="platform", uid=self.uid, reference=r["id"])[
                "items"
            ],
            [r],
        )
        self.assertFalse(
            {"sponsor", "policy", "balances"} & self.view()["items"][0].keys()
        )
        ref = dict(type="launchpool", id=r["id"])
        self.f.cmd(self.s, "ticket", receipt=ref, body="核对他人", want=422)
        key = self.f.cmd(self.b, "ticket", receipt=ref, body="请核对奖励池冻结数量")[
            "id"
        ]
        self.f.cmd(self.agent, "claim_ticket", id=key)
        card = self.f.api("/tickets/" + key + "/messages", self.agent)["caseReceipt"][
            "current"
        ]
        self.assertEqual(
            (card["asset"], card["amount"], card["lockMove"]),
            ("XLAN", "0.005", r["lockMove"]),
        )
        self.assertFalse(
            {"sponsor", "available", "position", "weight", "owner", "budget"}
            & card.keys()
        )
        self.assertIn(
            ref,
            [
                i["key"]
                for i in self.f.api("/tickets/records?type=launchpool", self.b)["items"]
            ],
        )
        self.audit(4)

    def test_damage_independently_rejected(self):
        self.prepare()
        self.act(self.b, "stake")
        self.audit(2)
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("DELETE FROM launch_events")
        for i, stmt in enumerate(
            [
                "UPDATE launch_pools SET budget=budget-1",
                "UPDATE launch_members SET weight='42'",
                "UPDATE launch_events SET remaining=0 WHERE action='stake'",
                "DELETE FROM launch_members",
                "DELETE FROM launch_events",
                "UPDATE commands SET fingerprint='gone' WHERE nonce IN (SELECT nonce FROM launch_events)",
                "DROP TABLE launch_pools",
            ]
        ):
            path = self.f.path / f"launch-{i}.sqlite3"
            with (
                closing(sqlite3.connect(self.f.db)) as src,
                closing(sqlite3.connect(path)) as db,
                db,
            ):
                src.backup(db)
                for trigger in [
                    "launch_terms",
                    "launch_event_fixed",
                    "launch_member_fixed",
                    "launch_event_retain",
                    "launch_member_retain",
                ]:
                    db.execute("DROP TRIGGER " + trigger)
                db.execute(stmt)
            inspect_copy(self.f, "audit-wallets", db=path, ok=False)


class SandboxPools(PlatformCase):
    setUpClass = classmethod(lambda cls: None)
    sandbox = True
    sql = Pools.sql
    preview = Pools.preview
    post = Pools.post
    act = Pools.act
    view = Pools.view
    events = Pools.events
    audit_fees = Pools.audit_fees
    audit = Pools.audit

    def setUp(self):
        self.f = Instance(sandbox=True).__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.admin = self.f.api("/login", data=self.f.staff["平台管理员"])["token"]
        self.f.cmd(self.admin, "sandbox_admin_fund")


class Settlement(SandboxPools):
    def test_twenty_accounts_precise_weights_early_exit_paused_expiry_recovery(self):
        self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )
        maker, _, _ = self.user("maker")
        self.f.cmd(maker, "sandbox_fund")
        self.move(maker, "futures", 900)
        self.order(maker, "sell", "4", 100, sym="SOL", venue="perp", leverage=5)
        people = []
        for i in range(20):
            t, uid, _ = self.user("holder" + str(i))
            people.append((t, uid))
            self.f.cmd(t, "sandbox_fund")
            self.move(t, "futures", 100)
            self.f.cmd(t, "set_xlan_mode", mode="earn", expected="0")
            self.order(t, "buy", ".2", 100, sym="SOL", venue="perp", leverage=5)
        self.pool = self.post(
            self.preview(minutes=1, budget="25.00000001", cap=".001")
        )["pool"]
        joins = []
        for i, (t, uid) in enumerate(people):
            entry = self.act(t, "stake", amount=".001" if i % 2 == 0 else ".0005")
            joins.append(entry)
        first = people[0][0]
        half = self.act(first, "redeem", amount=".0005")
        leave = self.act(people[1][0], "redeem", amount=".0005")
        self.f.cmd(
            self.admin,
            "user_control",
            target=people[2][1],
            field="frozen",
            value=True,
            reason="冻结时仍需退回本人的投入",
        )
        self.act(self.admin, "pause")
        before = self.view(first)["items"][0]
        self.assertEqual((before["participants"], before["state"]), (20, "paused"))
        self.sql("""CREATE TRIGGER block_batch BEFORE INSERT ON launch_events
            WHEN NEW.action='settle' AND (SELECT COUNT(*) FROM launch_events WHERE action='settle')>=17
            BEGIN SELECT RAISE(ABORT,'test interrupt');END""")
        self.audit(24)
        time.sleep(max(0, (before["endMs"] - int(time.time() * 1000) - 2500) / 1000))
        with second_service(self.f):
            self.wait_for(
                lambda: self.sql("select done from launch_pools") == [(16,)], 12
            )
            self.audit(40)
            self.assertEqual(
                self.sql("SELECT count(*) FROM launch_events WHERE action='settle'"),
                [(16,)],
            )
        self.f.stop()
        self.sql("DROP TRIGGER block_batch")
        self.f.start()
        self.wait_for(lambda: self.view(first)["items"][0]["state"] == "completed", 15)
        end = before["endMs"]
        weights = []
        for i, j in enumerate(joins):
            weight = int(D(j["delta"]) * 100000000) * (end - j["atMs"])
            if i == 0:
                weight -= 50000 * (end - half["atMs"])
            if i == 1:
                weight -= 50000 * (end - leave["atMs"])
            weights.append(weight)
        total = sum(weights)
        self.assertEqual(int(self.view(first)["items"][0]["totalWeight"]), total)
        paid = 0
        for i, (t, uid) in enumerate(people):
            (item,) = self.events(t, limit=1)["items"]
            self.assertEqual(item["action"], "settle")
            reward = 2500000001 * weights[i] // total
            paid += reward
            self.assertIsNone(item["debit"])
            self.assertEqual(D(item["paid"]), D(reward) / 100000000)
            self.assertEqual(self.wallet(t, "spot"), D(item["paid"]))
            self.assertEqual(self.wallet(t, asset="XLAN"), D(".001"))
            self.assertEqual(self.wallet(t, asset="XLAN", field="held"), 0)
        self.move(people[2][0], "funding", "0.001", source="spot", want=(403, 422))
        self.assertTrue(self.me(people[2][0])["user"]["frozen"])
        self.assertEqual(self.wallet(self.admin), 1000 - D(paid) / 100000000)
        self.assertEqual(self.wallet(self.admin, "launch_pool"), 0)
        self.assertEqual(
            self.sql("SELECT COUNT(*) FROM launch_events WHERE action='settle'"),
            [(20,)],
        )
        self.audit(45)
        self.preview(first, "redeem", amount=".0005", want=422)
        self.post(self.preview(minutes=1))
        self.audit(46)

    def test_empty_expiry_returns_budget_and_allows_republish(self):
        self.pool = self.post(self.preview(minutes=1, budget="7"))["pool"]
        self.assertEqual(self.wallet(self.admin), 993)
        self.wait_for(lambda: self.wallet(self.admin) == 1000, 72)
        item = self.view(self.admin, scope="platform")["items"][0]
        self.assertEqual(
            (item["returned"], item["done"], item["state"]), ("7", 0, "completed")
        )
        self.audit(2)


class MultiAsset(SandboxPools):
    def test_five_pools_share_free_principal_but_settle_separately(self):
        f = self.f
        f.cmd(self.admin, "sandbox_trade_assets")
        f.cmd(
            self.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )
        a, b = [self.user(alias)[0] for alias in ("five-maker", "five-taker")]
        for t in (a, b):
            f.cmd(t, "sandbox_fund")
            self.move(t, "futures", 200)
            f.cmd(t, "set_xlan_mode", mode="earn", expected="0")
        self.wait_for(
            lambda: (f.api("/market?venue=perp&symbol=SOL")["mark"] or {}).get("fresh")
        )
        self.order(a, "sell", ".4", 100, sym="SOL", venue="perp", leverage=5)
        self.order(b, "buy", ".4", 100, sym="SOL", venue="perp", leverage=5)
        coins = {
            "USDT": "3.1",
            "BTC": "0.00000001",
            "ETH": "0.005",
            "BNB": "0.08",
            "SOL": "0.65",
        }
        original = {s: self.wallet(self.admin, asset=s) for s in coins}
        pools = {
            s: self.post(self.preview(asset=s, budget=n, minutes=1))["pool"]
            for s, n in coins.items()
        }
        self.pool = pools["USDT"]
        stale = self.preview(a, "stake", amount=".0002", pool=pools["BTC"])
        for i, (asset, pool) in enumerate(pools.items()):
            self.assertEqual(
                self.wallet(self.admin, "launch_pool", asset), D(coins[asset])
            )
            if i == 1:
                self.post(stale, a, want=422)
            self.act(a, "stake", amount=".0002", pool=pool)
            self.act(b, "stake", amount=".0004", pool=pool)
            self.assertEqual(self.view(a, asset=asset)["items"][0]["id"], pool)
        self.assertEqual(self.view(a)["available"], "0")
        self.preview(a, "stake", amount="0.00000001", want=422)
        reserves = f.api("/wallets/reserves?wallet=funding&asset=XLAN", a)
        self.assertEqual((reserves["count"], reserves["explained"]), (5, "0.001"))
        self.audit(15)
        end = max(p["endMs"] for p in self.view(a)["items"])
        time.sleep(max(0, (end - int(time.time() * 1000)) / 1000))
        self.wait_for(
            lambda: all(x["state"] == "completed" for x in self.view(a)["items"]), 15
        )
        for s, pool in pools.items():
            r = self.view(a, pool=pool)["items"][0]
            distributed = sum(self.wallet(t, "spot", s) for t in (a, b))
            self.assertEqual(distributed, D(r["paid"]))
            self.assertEqual(distributed + D(r["returned"]), D(coins[s]))
            self.assertEqual(
                self.wallet(self.admin, asset=s) + distributed, original[s]
            )
            self.assertEqual(self.wallet(self.admin, "launch_pool", s), 0)
            if s == "BTC":
                self.assertEqual(distributed, 0)
                for t in (a, b):
                    item = self.events(t, pool=pool)["items"][0]
                    self.assertIsNone(item["credit"])
                    self.assertIsNotNone(item["lockMove"])
            else:
                self.assertGreater(distributed, 0)
        self.assertEqual(self.view(a)["available"], "0.001")
        self.assertEqual(self.view(b)["available"], "0.002")
        self.audit(30)
