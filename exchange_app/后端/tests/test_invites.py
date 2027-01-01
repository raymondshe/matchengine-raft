"""Two signed installations, fee receipts and a private disposable ledger."""

import copy
import json
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
from urllib.parse import urlencode

import test_trade_commissions as fees
from test_c2c_incoming import second_service
from test_email_security import new_device
from test_ledger_recovery import command
from test_platform import PlatformCase

PATH = "/invites"


def key():
    return uuid.uuid4().hex


def creds(name):
    email = name + "_" + key()[:6] + "@customer.test"
    return {"email": email, "login": email, "nick": name, "password": key()}


class Invites(PlatformCase):
    setUpClass = classmethod(lambda cls: None)
    publish = fees.TradingCommissions.publish
    policy = fees.TradingCommissions.policy
    sql = fees.TradingCommissions.sql
    audit_fees = fees.TradingCommissions.audit_fees
    trader = fees.TradingCommissions.trader

    def setUp(self):
        fees.TradingCommissions.setUp(self)
        self.host = copy.copy(self.f)
        self.host.device = new_device()
        self.hc = creds("inviter")
        self.h = self.host.signup(self.hc)["token"]
        self.hid = self.host.api("/me", self.h)["user"]["id"]

    def view(self, t=None, service=None, want=200, **query):
        return (service or self.f).api(
            PATH + "?" + urlencode(query), t or self.b, want=want
        )

    def mine(self, **query):
        return self.view(self.h, self.host, **query)

    def desk(self, **query):
        return self.view(self.admin, scope="platform", **query)

    def enable(self, active=True, **kwargs):
        return self.f.cmd(
            self.admin,
            "set_invite_program",
            expected=self.desk()["policy"]["revision"],
            active=active,
            version=1,
            **kwargs,
        )

    def link(self, spot=4, perp=2, **kwargs):
        return self.host.cmd(
            self.h,
            "invite_create",
            spot=spot,
            perp=perp,
            expected=self.mine()["policy"]["revision"],
            **kwargs,
        )

    def retire(self, code, **kwargs):
        return self.host.cmd(self.h, "invite_retire", code=code, **kwargs)

    def prepare(self, spot=4, perp=2):
        self.enable()
        self.code = self.link(spot, perp)["code"]
        self.bc = creds("invited")
        self.b = self.f.signup({**self.bc, "inviteCode": self.code})["token"]
        self.uid = self.me(self.b)["user"]["id"]

    def book(self, spot=4, perp=2):
        self.prepare(spot, perp)
        self.credit(self.b, 5000)
        self.move(self.b, "spot", 3200)
        self.s, self.sid = self.trader("liquidity", 5, "ETH")
        self.publish(0, 1000)
        self.wait_for(
            lambda: (self.f.api("/market?venue=spot&symbol=ETH")["mark"] or {}).get(
                "fresh"
            )
        )

    def buy(self, q=".5"):
        self.order(self.s, "sell", q, 2000)
        r = self.order(self.b, "buy", q, 2000)
        self.assertEqual(r["state"], "filled")
        return r["id"]

    def verify(self, count):
        fee = self.audit_fees()
        r = self.f.api("/staff/ledger/audit", self.admin)
        self.assertEqual(
            (r["mismatches"], r["inviteAwards"], fee["invite"]["entries"]),
            (0, count, count),
            r.get("issues"),
        )
        for audit in [
            "audit-wallets",
            "audit-support",
            "audit-spot-settlements",
            "audit-perp-closes",
        ]:
            self.f.cli(audit)

    def test_spot_original_asset_shared_and_private_case(self):
        self.book()
        oid = self.buy()
        guest = self.view()["items"][0]
        owner = self.mine()["items"][0]
        self.assertEqual(
            (
                guest["direction"],
                guest["asset"],
                guest["order"],
                guest["amount"],
                guest["basis"],
            ),
            ("friend", "ETH", oid, "0.00002", "0.0005"),
        )
        self.assertEqual(
            (owner["direction"], owner["pct"], owner["amount"]),
            ("inviter", 6, "0.00003"),
        )
        self.assertEqual(self.wallet(self.b, asset="ETH"), D("0.00002"))
        self.assertTrue(
            {
                "guest",
                "owner",
                "order",
                "fill",
                "basis",
                "symbol",
                "xlan",
                "reason",
            }.isdisjoint(owner)
        )
        self.assertNotIn(self.uid, json.dumps(self.mine()))
        self.assertNotIn(self.hid, json.dumps(self.view()))
        row = self.desk(uid=self.uid, id=owner["id"])["items"][0]
        self.assertEqual(
            (row["owner"], row["guest"], row["paid"], row["reason"], row["rate"]),
            (self.hid, self.uid, "0.0005", "ok", 10),
        )
        self.assertEqual(self.mine(view="links")["items"][0]["traded"], 1)
        ref = {"type": "invite", "id": owner["id"]}
        f = self.f
        self.assertEqual(
            self.host.api("/tickets/records?type=invite", self.h)["items"][0]["key"],
            ref,
        )
        f.api("/tickets/receipt", self.s, ref, want=422)
        for who, service, expected in [(self.h, self.host, owner), (self.b, f, guest)]:
            i = service.cmd(who, "ticket", receipt=ref, body="核对邀请返佣")["id"]
            path = "/tickets/" + i + "/messages"
            self.assertIsNone(f.api(path, self.agent)["caseReceipt"])
            f.cmd(self.agent, "claim_ticket", id=i)
            proof = f.api(path, self.agent)["caseReceipt"]["current"]
            self.assertEqual(proof["amount"], expected["amount"])
            self.assertTrue(
                {
                    "uid",
                    "owner",
                    "guest",
                    "code",
                    "basis",
                    "order",
                    "xlan",
                    "debit",
                    "fill",
                }.isdisjoint(proof)
            )
        self.verify(1)

    def test_default_off_device_guard_challenge_binds_code_and_failed_join_rolls_back(
        self,
    ):
        f = self.f
        self.assertFalse(self.mine()["policy"]["active"])
        self.link(want=422)
        self.enable()
        code = self.link()["code"]
        v = {**creds("newuser"), "inviteCode": code}
        self.host.api("/auth/challenge", data={**v, "purpose": "register"}, want=422)
        proof = f.email_proof("register", v)
        for other in ["", self.link(7)["code"]]:
            f.api("/register", data={**v, **proof, "inviteCode": other}, want=422)
        self.retire(code)
        f.api("/register", data={**v, **proof}, want=422)
        self.assertFalse(self.sql("SELECT 1 FROM users WHERE login=?", (v["email"],)))
        f.api("/auth/challenge", data={**v, "purpose": "register"}, want=422)
        self.assertEqual(self.mine()["summary"]["joined"], 0)
        self.verify(0)

    def test_codes_retire_and_pause_only_affect_future_operations(self):
        self.book()
        self.retire(self.code)
        self.buy(".1")
        self.assertEqual(self.view()["summary"]["binding"]["code"], self.code)
        self.enable(False)
        self.buy(".1")
        self.assertEqual(len(self.mine()["items"]), 1)
        self.enable()
        self.buy(".1")
        self.assertEqual(len(self.mine()["items"]), 2)
        self.assertEqual(self.mine(view="links", active="true")["items"], [])
        self.assertEqual(
            self.desk(view="links", active="false")["items"][0]["joined"], 1
        )
        self.verify(2)

    def test_guest_xlan_and_vip_refunds_are_removed_before_sharing(self):
        self.book(5)
        f = self.f
        f.cmd(self.admin, "set_vip_program", expected="0", active=True, version=1)
        f.cmd(self.b, "set_xlan_mode", mode="earn", expected="0")
        self.buy()
        rev = f.api("/fees/xlan", self.b)["revision"]
        f.cmd(self.b, "set_xlan_mode", mode="auto", expected=rev)
        self.buy(".1")
        v = self.desk()["items"][0]
        self.assertEqual(
            (
                v["paid"],
                v["xlanRefund"],
                v["vipRefund"],
                v["basis"],
                v["inviter"],
                v["friend"],
            ),
            ("0.0001", "0.00002", "0.000004", "0.000076", "0.0000038", "0.0000038"),
        )
        self.verify(2)

    # Further markets and control boundaries
    def with_bnb(self):
        from native_fixture import NativeFixture
        from test_bnb_fees import BnbFees

        self.node = NativeFixture(self.f)
        self.addCleanup(self.node.close)
        BnbFees.bnb(self, self.b)
        BnbFees.setting(self, self.b)
        self.wait_for(
            lambda: (self.f.api("/market?venue=spot&symbol=BNB")["mark"] or {}).get(
                "fresh"
            )
        )

    def test_bnb_conversion_and_margin_rebate_wait_for_original_fee_asset(self):
        from test_bnb_fees import BnbFees

        self.book()
        self.with_bnb()
        self.buy(".1")
        self.assertEqual(
            (self.mine()["items"][0]["amount"], self.view()["items"][0]["amount"]),
            ("0.0000225", "0.000015"),
        )
        self.move(self.b, "margin:ETH", 500)
        BnbFees.delay_rebate(self)
        BnbFees.match(self, "margin")
        self.assertEqual(len(self.mine()["items"]), 1)
        self.verify(1)
        self.enable(False)
        self.f.stop()
        self.sql("DROP TRIGGER hold_rebate")
        self.f.start()
        self.wait_for(lambda: len(self.mine()["items"]) == 2)
        row = self.desk(market="margin")["items"][0]
        self.assertEqual(
            (row["basis"], row["asset"], row["friend"], row["inviter"], row["policy"]),
            ("0.000375", "BNB", "0.000015", "0.0000225", "1"),
        )
        self.assertEqual(self.wallet(self.b, asset="BNB"), D(".00003"))
        self.verify(2)

    def test_perpetual_bnb_fees_and_native_close_use_futures_split(self):
        self.book()
        self.with_bnb()
        self.move(self.b, "futures", 1, "BNB", source="spot")
        self.move(self.b, "futures", 500)
        maker, _ = self.trader("perp-seller", 500, wallet="futures")
        self.publish(200, 500, "perp", "SOL")
        self.f.cmd(self.b, "set_perp_bnb_fee", enabled=True, expected="0")
        fields = {"venue": "perp", "sym": "SOL", "leverage": 5}
        self.order(self.b, "buy", 1, 100, **fields)
        self.order(maker, "sell", 1, 100, **fields)
        row = self.desk()["items"][0]
        self.assertEqual(
            (row["asset"], row["basis"], row["market"], row["share"], row["friend"]),
            ("BNB", "0.000045", "perp", 2, "0.0000009"),
        )
        rev = self.f.api("/fees/bnb", self.b)["futures"]["revision"]
        self.f.cmd(self.b, "set_perp_bnb_fee", enabled=False, expected=rev)
        c = self.f.api("/positions/risk?symbol=SOLUSDT", self.b)["selected"]["id"]
        self.order(maker, "buy", 1, 100, intent="close", contract=c, **fields)
        self.order(self.b, "sell", 1, 100, intent="close", contract=c, **fields)
        row = self.desk()["items"][0]
        self.assertEqual(
            (row["asset"], row["basis"], row["share"], row["inviter"], row["friend"]),
            ("USDT", "0.05", 2, "0.004", "0.001"),
        )
        self.verify(2)

    def test_direct_trade_frozen_and_same_installation_cannot_earn(self):
        f = self.f
        self.book()
        saved = f.device
        f.device = self.host.device
        self.credit(self.h, 1, native=True)
        self.move(self.h, "spot", 1, "ETH")
        self.order(self.h, "sell", ".1", 2000)
        f.device = saved
        self.order(self.b, "buy", ".1", 2000)
        self.assertEqual(self.desk()["items"][0]["reason"], "direct")
        f.cmd(
            self.admin,
            "user_control",
            target=self.hid,
            field="frozen",
            value=True,
            reason="风险检查",
        )
        self.buy(".1")
        f.cmd(
            self.admin,
            "user_control",
            target=self.hid,
            field="frozen",
            value=False,
            reason="解除限制",
        )
        self.assertEqual(self.desk()["items"][0]["reason"], "restricted")
        data = {**self.hc, **f.email_proof("device", self.hc)}
        self.h = f.api("/login", data=data)["token"]
        self.buy(".1")
        self.assertEqual(self.desk()["items"][0]["reason"], "device")
        self.assertEqual(self.view(self.h)["items"], [])
        self.assertTrue(
            all(
                x["state"] == "excluded" and x["amount"] == "0"
                for x in self.view()["items"]
            )
        )
        self.verify(3)

    def test_inviter_bonus_uses_only_prior_holdings_and_never_changes_friend_rate(self):
        self.book()
        f = self.f
        t, _ = self.trader("large-inventory", 100, "ETH")
        saved = f.device
        f.device = self.host.device
        self.credit(self.h, 110000)
        self.move(self.h, "spot", 110000)
        f.cmd(self.h, "set_xlan_mode", expected="0", mode="earn")
        f.device = saved
        for size, rate in [(5, 15), (45, 20)]:
            self.order(t, "sell", size, 2000)
            f.device = self.host.device
            self.order(self.h, "buy", size, 2000)
            f.device = saved
            self.buy(".1")
            r = self.desk()["items"][0]
            self.assertEqual((r["rate"], r["friend"]), (rate, "0.000004"))
            self.assertEqual(self.mine()["summary"]["rate"], rate)
            self.assertEqual(D(r["inviter"]), D(rate - 4) / 1000000)
        self.verify(2)

    def test_concurrent_creates_idempotency_resolution_and_link_pagination(self):
        self.enable()
        body = {"kind": "invite_create", "spot": 5, "perp": 7, "expected": "1"}
        nonce = key()
        f = self.f
        with second_service(f) as peer, ThreadPoolExecutor(5) as pool:

            def post(i):
                return (f if i % 2 else peer).api(
                    "/command", self.h, body, nonce, device=self.host.device
                )

            replies = list(pool.map(post, range(5)))
        self.assertTrue(all(x == replies[0] for x in replies))
        self.assertEqual(
            self.host.api(PATH + "/resolve", self.h, body, nonce)["item"], replies[0]
        )
        closed = key()
        self.assertEqual(
            self.host.api(PATH + "/resolve", self.h, body, closed)["status"],
            "abandoned",
        )
        self.host.api("/command", self.h, body, closed, want=409)
        self.link()
        top = self.mine(view="links", limit=1)
        self.assertEqual(
            self.mine(view="links", before=top["next"])["items"][0]["code"],
            replies[0]["code"],
        )
        self.link(spot=11, want=422)
        self.link(perp=-1, want=422)
        self.verify(0)

    # Recheck the accounting surfaces, policy authorization and partial writes.
    def test_authenticator_enforced_only_original_command_replays(self):
        from authenticator_fixture import enable, otp, setup

        f = self.f
        factor = setup(f, self.admin, f.staff["平台管理员"])
        self.assertTrue(enable(f, self.admin, factor)["enabled"])
        self.assertTrue(self.desk()["authenticatorRequired"])
        n = key()
        self.enable(nonce=n, want=428)
        self.enable(nonce=n, verification={"authenticatorCode": "bad"}, want=422)
        proof = {"authenticatorCode": otp(factor["setupKey"])}
        r = self.enable(nonce=n, verification=proof)
        self.assertEqual(
            f.cmd(
                self.admin,
                "set_invite_program",
                version=1,
                active=True,
                expected="0",
                nonce=n,
            ),
            r,
        )
        self.enable(False, verification=proof, want=422)
        self.verify(0)

    def test_rollback_if_second_credit_is_unavailable_retry_once(self):
        self.book()
        self.order(self.s, "sell", ".1", 2000)
        self.sql("""CREATE TRIGGER no_second BEFORE INSERT ON movements WHEN NEW.reason='好友交易返费'
                    BEGIN SELECT RAISE(ABORT,'test journal unavailable'); END""")
        uid = self.uid
        balance = self.wallet(self.b, "spot")
        n = key()
        self.order(self.b, "buy", ".1", 2000, want=500, nonce=n)
        self.assertEqual(self.wallet(self.b, "spot"), balance)
        self.assertFalse(self.sql("SELECT 1 FROM invite_awards"))
        self.assertFalse(
            self.sql("SELECT 1 FROM commands WHERE uid=? AND nonce=?", (uid, n))
        )
        self.assertFalse(
            self.sql("SELECT 1 FROM movements WHERE reason='邀请成交返佣'")
        )
        self.sql("DROP TRIGGER no_second")
        first = self.order(self.b, "buy", ".1", 2000, nonce=n)
        self.assertEqual(first, self.order(self.b, "buy", ".1", 2000, nonce=n))
        self.verify(1)

    def test_ledger_rebuild_rejects_mutation_even_if_guards_are_restored(self):
        self.book()
        self.buy()
        self.verify(1)
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("UPDATE invite_awards SET share=1")
        self.f.stop()
        for i, stmt in enumerate(
            [
                "UPDATE invite_awards SET xlan=1",
                "UPDATE invite_awards SET basis=1+basis",
                "UPDATE invite_awards SET rate=15",
                "UPDATE invite_links SET spot=2",
                "DELETE FROM invite_members",
                "UPDATE commands SET fingerprint='bad' WHERE nonce IN (SELECT nonce FROM invite_links)",
                "UPDATE movements SET ref='bad' WHERE reason='邀请成交返佣'",
                "DELETE FROM invite_risk",
                "DELETE FROM invite_awards",
                "DELETE FROM invite_due",
            ]
        ):
            path = self.f.path / f"broken-{i}.sqlite3"
            with (
                closing(sqlite3.connect(self.f.db)) as src,
                closing(sqlite3.connect(path)) as db,
                db,
            ):
                src.backup(db)
                guards = db.execute(
                    "SELECT name,sql FROM sqlite_schema WHERE type='trigger' AND name GLOB 'invite_*'"
                ).fetchall()
                for name, _ in guards:
                    db.execute("DROP TRIGGER " + name)
                db.execute(stmt)
                for _, sql in guards:
                    db.execute(sql)
            self.assertIn(
                "资金总账", command(self.f, "audit-wallets", db=path, ok=False)
            )
            command(self.f, "audit-trade-fees", db=path, ok=False)
        self.f.start()

    def test_filter_roles_exact_dust_and_no_chain_of_commission(self):
        self.book(0)
        f = self.f
        f.api(PATH, want=401)
        self.view(self.agent, scope="platform", want=403)
        self.view(self.b, scope="platform", want=403)
        self.view(self.admin, want=403)
        self.view(self.b, uid=self.hid, want=403)
        f.cmd(
            self.agent,
            "set_invite_program",
            active=False,
            expected="1",
            version=1,
            want=403,
        )
        f.cmd(self.b, "invite_retire", code=self.code, want=422)
        self.buy(".1")
        self.assertEqual(self.view()["items"][0]["state"], "zero")
        self.assertEqual(self.view()["summary"]["totals"], [])
        self.publish(0, 4)
        for _ in range(3):
            self.buy(".0025")
        self.assertEqual(len(self.mine()["items"]), 1)
        self.assertEqual(self.desk()["items"][0]["inviter"], "0")
        r = self.view(limit=2)
        self.assertEqual(len(r["items"]), 2)
        next_page = self.view(limit=2, before=r["next"])
        self.assertEqual(len({i["id"] for i in r["items"] + next_page["items"]}), 4)
        self.assertEqual(self.view(self.s, id=r["items"][0]["id"])["items"], [])
        self.assertEqual(self.desk(market="perp")["items"], [])
        self.assertEqual(self.mine(direction="friend")["items"], [])
        code = f.cmd(self.b, "invite_create", spot=5, perp=5, expected="1")["code"]
        saved = f.device
        other_device = new_device()
        f.device = other_device
        second = f.signup({**creds("secondary"), "inviteCode": code})["token"]
        self.credit(second, 500)
        self.move(second, "spot", 500)
        f.device = saved
        self.publish(0, 1000)
        self.order(self.s, "sell", ".1", 2000)
        # All customer sessions are tied to their original installation.
        f.device = other_device
        self.order(second, "buy", ".1", 2000)
        f.device = saved
        self.assertEqual(
            self.view(direction="inviter")["items"][0]["amount"], "0.000005"
        )
        self.assertEqual(len(self.mine()["items"]), 1)
        self.verify(5)

    def test_fill_receipts_and_bnb_snapshots_before_and_after_deferred_payment(self):
        from statement_fixture import read_statement
        from test_bnb_fees import BnbFees

        f = self.f
        self.book()
        self.with_bnb()
        self.move(self.b, "margin:ETH", 500)
        BnbFees.delay_rebate(self)
        order, _ = BnbFees.match(self, "margin")
        today = f.api("/statements", self.b)["today"]
        terms = {
            "kind": "trades",
            "startDate": today,
            "endDate": today,
            "asset": "ETH",
            "account": "margin:ETH",
        }
        self.sql(
            "CREATE TRIGGER hold_csv AFTER INSERT ON account_statements BEGIN UPDATE account_statements SET next_ms=next_ms+3600000 WHERE seq=NEW.seq; END"
        )
        pre = f.api("/statements", self.b, terms, key())["item"]["id"]
        self.sql("DROP TRIGGER hold_rebate")
        self.wait_for(lambda: bool(self.mine()["items"]))
        self.sql("DROP TRIGGER hold_csv")
        post = f.api("/statements", self.b, terms, key())["item"]["id"]
        self.sql("UPDATE account_statements SET next_ms=0")
        self.wait_for(
            lambda: all(
                x["state"] == "ready" for x in f.api("/statements", self.b)["items"]
            )
        )
        before, after = [read_statement(f, self.b, i)[0] for i in [pre, post]]
        self.assertEqual((before["好友返费"], before["邀请返费凭证"]), ("", ""))
        row = self.view()["items"][0]
        self.assertEqual(
            (after["好友返费"], after["好友返费资产"], after["邀请返费凭证"]),
            ("0.000015", "BNB", row["id"]),
        )
        detail = f.api("/orders/receipt?order=" + order, self.b)["items"][0]
        self.assertEqual(detail["commission"]["invite"]["id"], row["id"])
        self.assertNotIn("owner", detail["commission"]["invite"])
        self.assertEqual(
            next(
                x
                for x in f.api("/fees/entries?venue=spot&symbol=ETH", self.admin)[
                    "items"
                ]
                if x["order"] == order
            )["invite"]["id"],
            row["id"],
        )
        self.verify(1)
