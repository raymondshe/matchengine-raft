"""Device signed support images on isolated Rust services, including private binary uploads."""

import base64
import json
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_c2c_reviews import receipt_png
from test_email_security import new_device
from test_ledger_recovery import command


def key():
    return uuid.uuid4().hex


class Photos(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.uid, self.creds = self.user("support-photos")
        self.b, self.bid, _ = self.user("peer-photos")
        self.t = self.room()
        self.root = "/tickets/" + self.t + "/images"

    def room(self):
        return self.f.cmd(self.a, "ticket", subject="交易支持", body="请核对我的交易")[
            "id"
        ]

    def sql(self, stmt, bind=()):
        with closing(sqlite3.connect(self.f.db)) as db, db:
            return db.execute(stmt, bind).fetchall()

    def upload(
        self,
        who=None,
        img=None,
        k=None,
        want=200,
        root=None,
        writer=None,
        multi=False,
        signed=None,
    ):
        f = writer or self.f
        path = root or self.root
        img = receipt_png() if img is None else img
        headers = f.request_headers(
            path, "POST", signed or img, who or self.a, k if k is not None else key()
        )
        if multi:
            img = (
                b'--unit\r\nContent-Disposition: form-data; name="receipt"; filename="test.png"\r\nContent-Type: image/png\r\n\r\n'
                + img
                + b"\r\n--unit--\r\n"
            )
            mime = "multipart/form-data; boundary=unit"
        else:
            mime = "application/octet-stream"
        req = Request(
            f.base + "/api" + path, headers={**headers, "Content-Type": mime}, data=img
        )
        try:
            response = urlopen(req, timeout=12)
        except HTTPError as err:
            response = err
        with response:
            body = json.load(response)
            self.assertEqual(response.status, want, body.get("error"))
            if want == 200:
                self.assertEqual(response.headers.get("cache-control"), "no-store")
            return body

    def history(self, who=None, suffix=""):
        return self.f.api("/tickets/" + self.t + "/messages" + suffix, who or self.a)

    def claim(self):
        self.f.cmd(self.support, "claim_ticket", id=self.t)

    def close_room(self):
        self.f.cmd(self.a, "end_ticket", id=self.t)

    def resolve(self, k, who=None):
        return self.f.api(self.root + "/resolve", who or self.a, {}, nonce=k)

    def verify(self, images):
        self.assertEqual(self.sql("SELECT count(*) FROM support_photos"), [(images,)])
        report = command(self.f, "audit-support")
        self.assertEqual((report["photos"], report["mismatches"]), (0, 0))
        self.f.cli("audit-wallets")

    def test_two_way_claim_unclaim_late_retries_and_previews(self):
        f = self.f
        k = key()
        self.upload(self.support, want=403)
        a = self.upload(k=k, multi=True)
        self.assertEqual(
            a,
            {
                "owner": self.uid,
                "ticket": self.t,
                "id": a["id"],
                "status": "posted",
                "operation": k,
            },
        )
        seq = a["id"]
        path = self.root + "/" + seq
        self.assertEqual(self.upload(k=k), a)
        self.assertEqual(self.resolve(k), a)
        self.assertEqual(self.history(self.support)["messages"], [])
        f.api(path, self.support, want=403)
        f.api(path, self.b, want=422)
        self.upload(self.b, want=422)
        f.api("/tickets/" + self.room() + "/images/" + seq, self.a, want=422)
        self.claim()
        thread = self.history(self.support)
        m = thread["messages"][-1]
        self.assertEqual(
            (m["body"], m["cursor"], m["image"]["id"]), ("[图片]", seq, seq)
        )
        self.assertEqual(m["image"]["expires"] - m["created"], 30 * 86400)
        for who in [self.admin, self.support, self.a]:
            v = f.api(path, who)
            self.assertEqual(
                (v["width"], v["height"], v["mime"]), (16, 12, "image/jpeg")
            )
            for s in (v["base64"], m["image"]["preview"]):
                jpg = base64.b64decode(s, validate=True)
                self.assertTrue(jpg.startswith(b"\xff\xd8"))
                self.assertNotIn(b"integration-private-metadata", jpg)
            self.assertFalse(
                {"original_hash", "sha", "nonce", "filename"}.intersection(v)
            )
        f.api("/tickets/" + self.t + "/read", self.support, {"seq": seq})
        self.assertEqual(self.history()["peerReadThrough"], seq)
        reply = self.upload(self.support, img=receipt_png(123))
        v = self.history(suffix="?after=" + seq)["messages"]
        self.assertEqual([r["cursor"] for r in v], [reply["id"]])
        listing = f.api("/tickets/inbox", self.a)
        self.assertTrue(listing["supportUnread"])
        self.assertIn("[图片]", json.dumps(listing, ensure_ascii=False))
        self.assertNotIn(m["image"]["preview"], json.dumps(listing))
        self.assertEqual(
            self.history(suffix="?before=" + reply["id"])["messages"][-1], m
        )
        f.cmd(self.support, "unclaim_ticket", id=self.t)
        f.api(path, self.support, want=403)
        self.upload(self.support, want=403)
        self.close_room()
        self.assertEqual(self.upload(k=k), a)
        self.upload(want=422)
        self.upload(self.admin, want=422)
        self.assertEqual(f.api(path, self.a)["id"], seq)
        self.verify(2)

    def test_wrong_image_nonce_signatures_and_rollback(self):
        self.upload(img=b"<html>not an image</html>", want=422)
        self.upload(img=b"", want=422)
        self.upload(img=receipt_png()[:42], want=422)
        self.upload(signed=receipt_png(177), want=401)
        self.upload(k="", want=422)
        k = key()
        self.sql(
            "CREATE TRIGGER hold_photo BEFORE INSERT ON support_photo_ops BEGIN SELECT RAISE(ABORT,'test upload failure'); END"
        )
        self.upload(k=k, want=500)
        self.assertEqual(len(self.history()["messages"]), 1)
        self.verify(0)
        self.sql("DROP TRIGGER hold_photo")
        r = self.upload(k=k)
        self.upload(k=k, img=receipt_png(112), want=409)
        self.upload(k=k, root="/tickets/" + self.room() + "/images", want=409)
        jpg = base64.b64decode(self.f.api(self.root + "/" + r["id"], self.a)["base64"])
        self.upload(img=jpg)
        self.verify(2)

    def test_pending_abandon_and_two_processes_commit_one(self):
        k = key()
        with second_service(self.f) as other, ThreadPoolExecutor(6) as pool:
            writes = list(
                pool.map(
                    lambda i: self.upload(k=k, writer=self.f if i % 2 else other),
                    range(6),
                )
            )
            self.assertTrue(all(item == writes[0] for item in writes))
            new = key()
            self.assertEqual(self.resolve(new)["status"], "abandoned")
            self.upload(k=new, writer=other, want=409)
            self.assertIsNone(self.resolve(new)["id"])
        self.assertEqual(len(self.history()["messages"]), 2)
        self.verify(1)

    # Stream a partial body across a concurrent session or ticket transition.
    def slow(self, who, change, status=401, nonce=None):
        img = receipt_png(94)
        url = urlsplit(self.f.base)
        with closing(HTTPConnection(url.hostname, url.port, timeout=12)) as h:
            h.putrequest("POST", "/api" + self.root)
            headers = self.f.request_headers(
                self.root, "POST", img, who, nonce or key()
            )
            for k, v in {
                **headers,
                "Content-Length": str(len(img)),
                "Content-Type": "application/octet-stream",
            }.items():
                h.putheader(k, v)
            h.endheaders(img[:32])
            change()
            h.send(img[32:])
            with h.getresponse() as r:
                self.assertEqual(r.status, status)

    def test_session_claim_and_delayed_upload_cannot_cross_fence(self):
        f = self.f
        self.claim()
        self.slow(
            self.support, lambda: f.cmd(self.support, "unclaim_ticket", id=self.t), 403
        )
        k = key()
        self.slow(self.a, lambda: self.resolve(k), 409, nonce=k)
        device = new_device()
        proof = f.email_proof("device", self.creds, device)
        self.slow(
            self.a, lambda: f.api("/login", data={**self.creds, **proof}, device=device)
        )
        self.verify(0)

    def test_quota_is_per_party_and_no_extra_messages(self):
        self.claim()
        for i in range(12):
            self.upload(img=receipt_png(i))
            self.upload(self.support, img=receipt_png(i + 20))
        self.upload(want=422)
        self.upload(self.admin, want=422)
        self.upload(self.support, want=422)
        self.assertEqual(len(self.history()["messages"]), 25)
        self.verify(24)

    def test_large_multipart_and_ticket_bound_paging_after_restart(self):
        r = self.upload(img=receipt_png(note=b"secret" * 150000), multi=True)
        for i in range(101):
            self.f.cmd(self.a, "message", id=self.t, body="核对进度 " + str(i))
        seq = self.upload()["id"]
        self.f.stop()
        self.f.start()
        top = self.history()["messages"]
        self.assertEqual(len(top), 100)
        self.assertEqual(top[-1]["image"]["id"], seq)
        self.assertEqual(sum("image" in x for x in top), 1)
        before = self.history(suffix="?before=" + top[0]["cursor"])["messages"]
        self.assertEqual(before[1]["image"]["id"], r["id"])
        self.assertEqual(len(before), 4)
        self.verify(2)

    def test_expiry_removes_bytes_but_preserves_message_and_replay(self):
        f = self.f
        k = key()
        seq = self.upload(k=k)["id"]
        f.stop()
        with closing(sqlite3.connect(f.db)) as db, db:
            sql = db.execute(
                "SELECT name,sql FROM sqlite_schema WHERE name IN ('support_photo_fixed','support_photo_ops_fixed','support_photo_message')"
            ).fetchall()
            for name, _ in sql:
                db.execute("DROP TRIGGER " + name)
            for table in ("messages", "support_photos", "support_photo_ops"):
                extra = ",expires=expires-2592100" if table == "support_photos" else ""
                db.execute(
                    "UPDATE "
                    + table
                    + " SET created=created-2592100"
                    + extra
                    + " WHERE seq=?",
                    (seq,),
                )
            for _, ddl in sql:
                db.execute(ddl)
        f.start()
        self.wait_for(
            lambda: (
                self.sql(
                    "SELECT jpeg IS NULL AND preview IS NULL AND purged>=expires FROM support_photos"
                )
                == [(1,)]
            )
        )
        pic = self.history()["messages"][-1]["image"]
        self.assertEqual(pic["state"], "expired")
        self.assertNotIn("preview", pic)
        f.api(self.root + "/" + seq, self.a, want=422)
        self.assertEqual(self.resolve(k)["id"], seq)
        self.assertEqual(self.upload(k=k)["id"], seq)
        self.verify(1)

    def test_emergency_channel_is_text_only(self):
        from test_account_protection import AccountProtection

        c = AccountProtection()
        c.uid, c.token, c.creds = self.uid, self.a, self.creds
        c.f, c.admin, c.support = self.f, self.admin, self.support
        c.new_device = new_device()
        c.submit(c.proof("disable"))
        form = {**c.proof("protection_help"), "body": "停用后的账户问题"}
        t = self.f.api("/auth/protection/help", data=form, device=c.new_device)[
            "ticket"
        ]
        self.f.cmd(self.support, "claim_ticket", id=t)
        self.upload(self.support, root="/tickets/" + t + "/images", want=422)
        self.upload(self.admin, root="/tickets/" + t + "/images", want=422)
        self.verify(0)

    def test_read_only_audit_rejects_corrupt_blobs_and_rewritten_source(self):
        self.upload()
        self.verify(1)
        for stmt in (
            "UPDATE support_photos SET jpeg=zeroblob(bytes)",
            "UPDATE support_photos SET preview=x'00'",
            "UPDATE messages SET body='altered' WHERE seq IN(SELECT seq FROM support_photos)",
            "DELETE FROM support_photo_ops",
        ):
            with self.assertRaises(sqlite3.IntegrityError):
                self.sql(stmt)
            target = self.f.path / (key() + ".sqlite3")
            with (
                closing(sqlite3.connect(self.f.db)) as a,
                closing(sqlite3.connect(target)) as b,
                b,
            ):
                a.backup(b)
                guards = b.execute(
                    "SELECT name,sql FROM sqlite_schema WHERE type='trigger' AND name GLOB 'support_photo*'"
                ).fetchall()
                for name, _ in guards:
                    b.execute("DROP TRIGGER " + name)
                b.execute(stmt)
                for _, ddl in guards:
                    b.execute(ddl)
            command(self.f, "audit-support", db=target, ok=False)
