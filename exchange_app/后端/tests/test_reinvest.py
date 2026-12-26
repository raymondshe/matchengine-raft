"""Opt-in reinvestment tested on isolated signed exchange ledgers."""

import json
import sqlite3
import tempfile
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
from pathlib import Path

import test_earn as earn
from test_c2c_incoming import second_service
from test_email_security import new_device
from test_ledger_recovery import command
from test_platform import PlatformCase

RESOLVE = "/earn/requests/resolve"


def shift_offer(f, key, seconds=3600):
    """Move only a disposable offer back, keeping every relative interval fixed."""
    path = Path(f.db).resolve(strict=True)
    if (
        path.parent.parent != Path(tempfile.gettempdir()).resolve()
        or not path.parent.name.startswith("exchange-qa-")
        or path.name != "exchange.sqlite3"
    ):
        raise ValueError("use fixture.Instance")
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("BEGIN IMMEDIATE")
        db.execute(
            "UPDATE earn_products SET start=start-?,ends=ends-?,updated=updated-? WHERE id=?",
            (seconds, seconds, seconds, key),
        )
        db.execute(
            "UPDATE earn_positions SET updated=updated-?,due=due-? WHERE product=?",
            (seconds, seconds, key),
        )
        db.execute(
            "UPDATE earn_events SET through=through-?,created=created-? WHERE product=?",
            (seconds, seconds, key),
        )
        ddl = db.execute(
            "SELECT sql FROM sqlite_schema WHERE name='earn_rule_keep'"
        ).fetchone()
        if ddl:
            db.execute("DROP TRIGGER earn_rule_keep")
            db.execute(
                "UPDATE earn_roll_rules SET created=created-? WHERE product=?",
                (seconds, key),
            )
            db.execute(ddl[0])
        records = db.execute(
            "SELECT uid,nonce,result FROM commands WHERE json_extract(result,'$.product')=?",
            (key,),
        ).fetchall()
        for uid, nonce, record in records:
            data = json.loads(record)
            for field in ["through", "start", "ends", "created"]:
                if field in data:
                    data[field] -= seconds
            db.execute(
                "UPDATE commands SET result=? WHERE uid=? AND nonce=?",
                (json.dumps(data, separators=(",", ":")), uid, nonce),
            )


def enable(f, t, product, limit="1"):
    p = next(x for x in f.api("/earn", t)["products"] if x["product"] == product)
    return dict(
        kind="earn_auto",
        product=product,
        revision=p["revision"],
        latest=p["roll"]["latest"],
        previous=p["roll"]["id"],
        limit=limit,
        enabled=limit != "0",
    )


class Roll(PlatformCase):
    setUpClass = classmethod(lambda cls: None)
    setUp = earn.Earn.setUp
    launch = earn.Earn.launch
    check = earn.Earn.integrity

    def create(self, amount="100", **kw):
        self.key = self.launch(**kw)
        self.f.cmd(self.a, "earn_subscribe", **earn.deposit(self.key, amount))
        self.assertEqual(self.view()["roll"]["state"], "off")

    def view(self, token=None, device=None):
        return self.f.api("/earn", token or self.a, device=device or self.f.device)[
            "products"
        ][0]

    def grant(self, limit="1", want=200):
        return self.f.api(
            "/command",
            self.a,
            enable(self.f, self.a, self.key, limit),
            earn.key(),
            want=want,
        )

    def next_reward(self, service=None, token=None, device=None):
        f = service or self.f

        def entries():
            return f.api(
                "/earn/history?op=reward", token or self.a, device=device or f.device
            )["items"]

        n = len(entries())
        shift_offer(self.f, self.key)
        self.wait_for(lambda: len(entries()) > n, 30)
        rows = entries()
        self.assertEqual(len(rows), n + 1)
        return rows[0]

    def manual(self):
        self.wait_for(lambda: self.view()["position"]["pending"] != "0")
        p = self.view()
        return dict(
            kind="earn_reinvest",
            product=self.key,
            amount=p["position"]["pending"],
            latest=p["roll"]["latest"],
            revision=p["revision"],
        )

    def test_explicit_amount_never_spends_existing_spot_and_replays_exactly_once(self):
        self.create()
        t, f = self.a, self.f
        self.move(t, "spot", 5)
        request = self.manual()
        f.api("/command", t, request | {"amount": "1"}, earn.key(), want=422)
        nonce = earn.key()
        with second_service(f) as peer, ThreadPoolExecutor(4) as ex:
            replies = list(
                ex.map(
                    lambda s: s.api("/command", t, request, nonce), [peer, f, f, peer]
                )
            )
        r = replies[0]
        self.assertTrue(all(i == r for i in replies))
        self.assertEqual(r["roll"]["amount"], request["amount"])
        self.assertEqual(r["roll"]["reason"], "manual")
        self.assertEqual(D(r["roll"]["spot"]) + D(request["amount"]), D(r["reward"]))
        self.assertEqual(self.wallet(t, "spot"), 5 + D(r["roll"]["spot"]))
        self.assertEqual(self.wallet(t, "earn"), 100 + D(request["amount"]))
        self.assertLess(int(r["rewardCredit"]), int(r["debit"]))
        self.assertLess(int(r["debit"]), int(r["credit"]))
        self.assertEqual(f.api(RESOLVE, t, request, nonce)["item"], r)
        f.api("/command", t, request, earn.key(), want=422)
        f.api("/command", t, request | {"amount": "0.1"}, nonce, want=422)
        link = dict(type="earn", id=r["id"])
        tid = f.cmd(t, "ticket", receipt=link, body="核对奖励复投")["id"]
        path = "/tickets/" + tid + "/messages"
        self.assertIsNone(f.api(path, self.agent)["caseReceipt"])
        f.cmd(self.agent, "claim_ticket", id=tid)
        card = f.api(path, self.agent)["caseReceipt"]["current"]
        self.assertEqual(card["roll"], r["roll"])
        self.assertFalse(
            {"principalAfter", "paidAfter", "generation", "limit"} & card.keys()
        )
        f.stop()
        f.start()
        self.assertEqual(f.api(RESOLVE, t, request, nonce)["item"], r)
        self.check()

    def test_automatic_cumulative_budget_bound_two_workers_and_no_principal_drift(self):
        self.create(bps=876)
        self.grant("0.0012")
        with second_service(self.f) as peer:
            a = self.next_reward(peer)
            self.assertEqual(a["roll"]["reason"], "applied")
            b = self.next_reward()
            self.assertEqual(b["roll"]["reason"], "limit")
            self.assertEqual(
                D(a["roll"]["amount"]) + D(b["roll"]["amount"]), D("0.0012")
            )
            c = self.next_reward(peer)
            self.assertEqual(
                c["roll"], dict(amount="0", spot=c["reward"], reason="limit")
            )
        self.assertEqual(self.wallet(self.a, "earn"), D("100.0012"))
        self.assertEqual(
            self.wallet(self.a, "spot"),
            sum(D(x["reward"]) for x in (a, b, c)) - D("0.0012"),
        )
        self.assertEqual(self.view()["roll"]["state"], "limit")
        self.grant("0.003")
        self.grant("0")
        self.assertNotIn("roll", self.next_reward())
        self.check()

    def test_personal_limit_full_redemption_and_old_approval_not_reused(self):
        self.create(personal="100.00000001")
        self.grant()
        row = self.next_reward()
        self.assertEqual(row["roll"]["amount"], "0.00000001")
        self.assertEqual(row["roll"]["reason"], "personal")
        self.f.cmd(
            self.a,
            "earn_redeem",
            product=self.key,
            amount=row["principalAfter"],
            account="funding",
        )
        self.f.cmd(self.a, "earn_subscribe", **earn.deposit(self.key, "50"))
        self.assertEqual(self.view()["roll"]["state"], "ended")
        self.assertNotIn("roll", self.next_reward())
        self.check()

    def test_product_pause_capacity_freeze_and_maturity_use_only_spot(self):
        self.create(cap="100.00000002", personal="100.00000002")
        self.grant()
        f = self.f
        f.cmd(self.admin, "earn_pause", product=self.key, revision=1)
        self.assertEqual(self.next_reward()["roll"]["reason"], "paused")
        f.cmd(self.admin, "earn_resume", product=self.key, revision=2)
        f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="测试冻结",
        )
        self.assertEqual(self.next_reward()["roll"]["reason"], "restricted")
        f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=False,
            reason="解除冻结",
        )
        actual = self.next_reward()
        self.assertEqual(actual["roll"]["amount"], "0.00000002")
        shift_offer(f, self.key, 86401)
        self.wait_for(lambda: not f.api("/earn", self.a)["products"], 25)
        self.assertEqual(self.wallet(self.a, "earn"), 0)
        last = f.api("/earn/history", self.a)["items"][0]
        self.assertEqual(last["state"], "mature")
        self.assertNotIn("roll", last)
        self.assertEqual(self.wallet(self.a, "spot"), 100 + D(last["paidAfter"]))
        self.check()

    def test_quota_reserved_by_another_holder_limits_partial_investment(self):
        self.create(cap="150.00000008", personal="140")
        peer, _, _ = self.user("earn-roll-peer")
        self.credit(peer, 100)
        self.f.cmd(peer, "earn_subscribe", **earn.deposit(self.key, "50"))
        self.grant()
        r = self.next_reward()
        self.assertEqual(r["roll"]["reason"], "capacity")
        self.assertEqual(r["roll"]["amount"], "0.00000008")
        self.assertEqual(self.view()["remaining"], "0")
        self.check()

    def test_scopes_current_device_and_cancelled_outcomes(self):
        t, f = self.a, self.f
        self.create()
        data = enable(f, t, self.key)
        nonce = earn.key()
        self.assertEqual(f.api(RESOLVE, t, data, nonce)["status"], "abandoned")
        f.api("/command", t, data, nonce, want=409)
        nonce = earn.key()
        r = f.api("/command", t, data, nonce)
        self.assertEqual(f.api(RESOLVE, t, data, nonce)["item"], r)
        f.api("/command", t, data, earn.key(), want=422)
        self.grant("0.3", want=422)
        self.grant("0")
        rules = f.api("/earn/auto", t)["items"]
        self.assertEqual([x["enabled"] for x in rules], [False, True])
        self.assertEqual(
            rules,
            f.api("/earn/auto?scope=platform&uid=" + self.uid, self.admin)["items"],
        )
        f.api("/earn/auto", want=401)
        for token in [t, self.agent]:
            f.api("/earn/auto?scope=platform&uid=" + self.uid, token, want=403)
            f.api("/earn/auto?uid=" + self.uid, token, want=403)
        f.api("/command", self.agent, data, earn.key(), want=422)
        f.api("/command", self.admin, data, earn.key(), want=422)
        self.check()

    def test_device_change_disarms_auto(self):
        f = self.f
        t, self.uid, credentials = self.user("switch-roll")
        self.a = t
        self.credit(t, 300)
        self.create()
        self.grant()
        device = new_device()
        proof = f.email_proof("device", credentials, device)
        token = f.api("/login", data=credentials | proof, device=device)["token"]
        self.assertEqual(self.view(token, device)["roll"]["state"], "device")
        row = self.next_reward(token=token, device=device)
        self.assertEqual(
            row["roll"], dict(reason="device", spot=row["reward"], amount="0")
        )
        self.check()

    def test_failure_rolls_back_all_wallet_legs_and_integrity_detects_modified_evidence(
        self,
    ):
        self.create()
        f = self.f
        body = self.manual()
        nonce = earn.key()
        with closing(sqlite3.connect(f.db)) as db, db:
            db.execute(
                "CREATE TRIGGER pause_roll BEFORE INSERT ON earn_roll_postings BEGIN SELECT RAISE(ABORT,'test reinvestment rollback'); END"
            )
        f.api("/command", self.a, body, nonce, want=500)
        self.assertEqual(self.wallet(self.a, "earn"), 100)
        self.assertEqual(self.wallet(self.a, "spot"), 0)
        self.assertEqual(self.view()["position"]["paid"], "0")
        with closing(sqlite3.connect(f.db)) as db, db:
            db.execute("DROP TRIGGER pause_roll")
        f.api("/command", self.a, body, nonce)
        self.grant("0.01")
        self.next_reward()
        self.check()
        for i, query in enumerate(
            [
                "DROP TABLE earn_roll_rules",
                "DROP TABLE earn_roll_postings",
                "UPDATE earn_events SET amount=amount+1 WHERE op='reward'",
                "DELETE FROM audit WHERE action='savings_auto'",
            ]
        ):
            copy = f.path / f"bad-roll-{i}.db"
            with (
                closing(sqlite3.connect(f.db)) as src,
                closing(sqlite3.connect(copy)) as dst,
                dst,
            ):
                src.backup(dst)
                dst.execute(query)
            command(f, "audit-wallets", db=copy, ok=False)
