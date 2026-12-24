"""Public authentication budgets, two workers, and ledger-backed timing receipts."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
import os
import sqlite3
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_email_security import new_device


LIMITS = "/staff/auth/request-limits"


def leave_time_for_batch(seconds=12):
    remaining = 300 - time.time() % 300
    if remaining < seconds:
        time.sleep(remaining + .1)


def fill_active_group(f, scope, target):
    # A controlled accounting fixture places one existing group just below its limit.
    with closing(sqlite3.connect(f.db)) as db, db:
        row = db.execute("SELECT subject,used FROM auth_request_windows WHERE scope=? AND period=unixepoch()/300",
                         (scope,)).fetchall()
        assert len(row) == 1, (scope, len(row))
        subject, used = row[0]
        for _ in range(used, target):
            db.execute("UPDATE auth_request_windows SET used=used+1 WHERE scope=? AND subject=?", (scope, subject))


def limited_response(f, path, data, device):
    raw = json.dumps(data).encode()
    req = Request(f.base + "/api" + path, data=raw,
                  headers=f.request_headers(path, 'POST', raw, device=device))
    try:
        urlopen(req, timeout=5).close()
    except HTTPError as response:
        with response:
            assert response.code == 429
            body = json.load(response)
            assert body["code"] == "AUTH_RETRY_LATER"
            assert int(response.headers["Retry-After"]) == (body["retryAfterMs"] + 999) // 1000
            assert response.headers["Cache-Control"] == "no-store"
            assert abs(body["retryAtMs"] - body["retryAfterMs"] - time.time() * 1000) < 3000
            return body
    raise AssertionError("authentication request exceeded its allowance")


class AuthenticationAdmission(ExpressCase):
    def setUp(self):
        leave_time_for_batch()
        super().setUp()
        self.owner, self.uid, self.credentials = self.user("登录限额顾客")
        self.alt = new_device()

    def scopes(self):
        return {r["scope"]: r for r in self.f.api(LIMITS, self.admin)["items"]}

    def test_two_workers_share_password_allowance_and_preserve_existing_session_on_restart(self):
        f = self.f
        self.credit(self.owner, 50)
        self.move(self.owner, "spot", 20)
        order = self.order(self.owner, "buy", ".01", 1900)
        start = self.scopes()["password_account"]["admitted"]
        with second_service(f) as peer, ThreadPoolExecutor(6) as pool:
            def request(i):
                return (f, peer)[i % 2].api("/login", data=self.credentials, device=self.alt, want=(200, 429))
            replies = list(pool.map(request, range(31)))
            self.assertEqual(sum(r.get("step") == "verify_device" for r in replies), 25)
            waits = [r for r in replies if r.get("code") == "AUTH_RETRY_LATER"]
            self.assertEqual(len(waits), 6)
            self.assertEqual(len({r["retryAtMs"] for r in waits}), 1)
            self.assertEqual(self.scopes()["password_account"]["admitted"], start + 25)
            self.assertEqual(self.scopes()["password_account"]["exhausted"], 1)
            f.stop()
            f.start()
            self.assertEqual(limited_response(f, "/login", self.credentials, self.alt)["retryAtMs"], waits[0]["retryAtMs"])
        f.stop()
        f.start()
        self.assertEqual(limited_response(f, "/login", self.credentials, self.alt)["retryAtMs"], waits[0]["retryAtMs"])
        self.assertEqual(f.api("/orders/receipt?order=" + order["id"], self.owner)["detail"]["state"], "open")
        self.assertEqual(self.wallet(self.owner, "spot", field="held"), 19)
        self.assertEqual(f.api("/auth/device-requests", self.owner)["items"], [])
        other, _, credentials = self.user("同网其他账户")
        self.assertEqual(f.api("/login", data=credentials, device=self.alt)["step"], "verify_device")
        self.assertTrue(self.me(other)["user"]["id"])

    def test_full_network_uses_reader_and_does_not_consume_other_accounts(self):
        f = self.f
        fill_active_group(f, "password_source", 99)
        self.assertEqual(f.api("/login", data=self.credentials, device=self.alt)["step"], "verify_device")
        previous = self.scopes()["password_account"]
        with closing(sqlite3.connect(f.db)) as db:
            db.execute("BEGIN IMMEDIATE")
            limited_response(f, "/login", self.f.staff["客服坐席"], self.alt)
            self.assertEqual(self.me(self.owner)["user"]["id"], self.uid)
            db.rollback()
        self.assertEqual(self.scopes()["password_account"], previous)
        self.assertEqual(self.scopes()["password_source"]["admitted"], 100)

    def test_resend_receipt_preserves_original_code_and_canonical_email(self):
        f = self.f
        credentials = {"email": "second-inbox@customer.test", "password": self.credentials["password"]}
        proof = f.email_proof("register", credentials, self.alt)
        request = {**credentials, "email": credentials["email"].upper(), "purpose": "register"}
        with second_service(f) as peer:
            waiting = limited_response(peer, "/auth/challenge", request, self.alt)
        with closing(sqlite3.connect(f.db)) as db:
            created, state = db.execute("SELECT created,status FROM email_challenges WHERE id=?", (proof["challenge"],)).fetchone()
        self.assertEqual(waiting["retryAtMs"], (created + 45) * 1000)
        self.assertEqual(state, "ready")
        result = f.api("/register", data={**credentials, **proof}, device=self.alt)
        self.assertTrue(f.api("/me", result["token"], device=self.alt)["user"]["id"])

    def test_hourly_retry_matches_tenth_latest_message(self):
        f = self.f
        address = "quota-inbox@customer.test"
        with closing(sqlite3.connect(f.db)) as db, db:
            now = int(time.time())
            for i in range(12):
                db.execute("INSERT INTO email_challenges(id,email,purpose,device_hash,generation,mac,created,expires,status) "
                           "VALUES(?,?,'register','fixture',0,?,?,?,'used')",
                           (str(i), address, bytes(32), now - 700 + i, now - 100 + i))
        limited = limited_response(f, "/auth/challenge", {"email":address, "purpose":"register"}, self.alt)
        self.assertEqual(limited["retryAtMs"], (now - 700 + 2 + 3600) * 1000)

    def test_mail_signup_and_recovery_have_independent_source_budgets(self):
        f = self.f
        c = {**self.credentials, "purpose": "recover"}
        f.api("/auth/recover", data=c, want=422)
        for scope, cap, path in [("signup_source", 45, "/register"), ("email_source", 60, "/auth/challenge"),
                                  ("recovery_source", 40, "/auth/recover")]:
            fill_active_group(f, scope, cap)
            with second_service(f) as peer:
                self.assertEqual(limited_response(peer, path, c, self.alt)["retryAtMs"] % 300000, 0)
            self.assertEqual(self.scopes()[scope]["exhausted"], 1)
        self.assertEqual(f.api("/login", data=self.credentials, device=self.alt)["step"], "verify_device")

    def test_existing_emergency_proof_can_disable_and_recover_receipt_while_passwords_wait(self):
        f = self.f
        proof = f.email_proof("disable", self.credentials, self.alt)
        fill_active_group(f, "password_source", 100)
        limited_response(f, "/login", self.credentials, self.alt)
        payload = {**proof, "email":self.credentials["email"], "purpose":"disable"}
        with second_service(f) as peer:
            receipt = peer.api("/auth/protection", data=payload, device=self.alt)
            self.assertEqual(receipt["action"], "disable")
            self.assertEqual(f.api("/auth/protection/receipt", data=payload, device=self.alt), receipt)
        f.api("/me", self.owner, want=401)
        scopes = self.scopes()
        self.assertEqual(scopes["protection_challenge"]["admitted"], 2)
        self.assertEqual(scopes["password_source"]["admitted"], 100)

    def test_pruning_is_bounded_and_admin_sees_only_aggregates(self):
        f = self.f
        f.api(LIMITS, want=401)
        for t in (self.owner, self.support):
            f.api(LIMITS, t, want=403)
        with closing(sqlite3.connect(f.db)) as db, db:
            period = int(time.time()) // 300
            db.executemany("INSERT INTO auth_request_windows VALUES('email_source',?,?,1)",
                           [(os.urandom(32), period-1) for _ in range(37)])
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute("DELETE FROM auth_request_windows WHERE period=?", (period,))
        report = f.api(LIMITS, self.admin)
        self.assertEqual((report["endMs"]-report["startMs"], report["windowSeconds"]), (300000, 300))
        self.assertEqual(sorted(r["limit"] for r in report["items"]), [25, 25, 40, 45, 60, 100, 100])
        self.assertNotIn("127.0.0.1", json.dumps(report))
        self.assertNotIn("@", json.dumps(report))
        f.api("/login", data=self.credentials, device=self.alt)
        with closing(sqlite3.connect(f.db)) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM auth_request_windows WHERE period<?", (period,)).fetchone()[0], 5)
            self.assertTrue(all(t == "blob" and n == 32 for t,n in db.execute("SELECT typeof(subject),length(subject) FROM auth_request_windows")))
