"""Ratings remain private. Only the owner can complete a separate return conversation."""

import json
import sqlite3
import subprocess
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing

from fixture import BIN
from test_c2c_express import ExpressCase


class ServiceQuality(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.uid, self.credentials = self.user("service")
        self.b, self.bid, _ = self.user("someone")

    def read(self, t, token=None, want=200):
        return self.f.api("/tickets/" + t + "/messages", token or self.a, want=want)

    def desk(self, query="", token=None, want=200):
        return self.f.api("/tickets/quality" + query, token or self.admin, want=want)

    def ticket(self, receipt=None):
        fields = {"receipt": receipt} if receipt else {"subject": "到账咨询"}
        t = self.f.cmd(self.a, "ticket", body="请帮我核实", **fields)["id"]
        self.f.cmd(self.support, "claim_ticket", id=t)
        m = self.f.cmd(self.support, "message", id=t, body="请查看钱包明细")
        self.f.cmd(self.a, "end_ticket", id=t)
        return t, str(m["seq"])

    @staticmethod
    def fields(t, seq, **kw):
        return dict(
            {
                "ticket": t,
                "stars": 2,
                "tag": "answer",
                "note": "需进一步核对 <img onerror=alert(1)>",
                "solved": False,
                "requested": True,
                "replySeq": seq,
            },
            **kw,
        )

    def rate(self, t, seq, **kw):
        return self.f.cmd(self.a, "support_rate", **self.fields(t, seq, **kw))

    def contact(self, t, **kw):
        return self.f.cmd(
            self.admin, "support_return", ticket=t, body="请打开钱包中的流水详情", **kw
        )

    def finish(self, t, room, last, action="confirmed", token=None, **kw):
        return self.f.cmd(
            token or self.a,
            "support_confirm",
            ticket=t,
            room=room,
            last=last,
            action=action,
            **kw,
        )

    def test_owner_and_staff_boundaries_private_feedback(self):
        self.f.api("/tickets/quality", want=401)
        for who in (self.support, self.a):
            self.desk(token=who, want=403)
        t, seq = self.ticket()
        self.assertEqual(self.read(t)["serviceQuality"]["status"], "eligible")
        for actor in (self.b, self.support, self.admin):
            self.f.cmd(actor, "support_rate", want=422, **self.fields(t, seq))
        for bad in (
            {"stars": True},
            {"stars": 0},
            {"stars": 6},
            {"stars": 1.1},
            {"tag": "fake"},
            {"replySeq": "01"},
            {"requested": 1},
            {"note": "好" * 301},
            {"note": " tail "},
            {"other": "1"},
            {"solved": True},
            {"solved": 0},
        ):
            self.rate(t, seq, want=422, **bad)
        self.assertEqual(self.desk()["items"], [])
        key = uuid.uuid4().hex
        r = self.rate(t, seq, nonce=key)
        self.assertEqual(r, self.rate(t, seq, nonce=key))
        self.assertEqual(
            self.f.api(
                "/tickets/submission",
                self.a,
                dict(kind="support_rate", **self.fields(t, seq)),
                key,
            )["item"],
            r,
        )
        self.rate(t, seq, want=422)
        self.read(t, self.b, 422)
        self.assertNotIn("serviceQuality", self.read(t, self.support))
        self.assertNotIn(
            "需进一步",
            json.dumps(
                self.f.api("/tickets/inbox?scope=staff", self.support),
                ensure_ascii=False,
            ),
        )
        self.assertEqual(
            self.read(t)["serviceQuality"], self.read(t, self.admin)["serviceQuality"]
        )
        for actor in (self.a, self.support):
            self.f.cmd(actor, "support_return", ticket=t, body="x", want=403)
        for actor in (self.b, self.admin, self.support):
            self.finish(t, None, None, token=actor, want=422)
        self.finish(t, None, None, "withdrawn")
        self.contact(t, want=422)
        self.assertEqual(self.desk()["summary"]["withdrawn"], 1)
        self.f.cli("audit-support")

    def test_no_rating_before_real_reply_and_last_responder_after_handoff(self):
        t = self.f.cmd(self.a, "ticket", subject="咨询", body="你好")["id"]
        self.assertNotIn("serviceQuality", self.read(t))
        self.f.cmd(self.support, "claim_ticket", id=t)
        self.f.cmd(self.support, "end_ticket", id=t)
        self.assertNotIn("serviceQuality", self.read(t))
        self.rate(t, "1", want=422)
        t = self.f.cmd(self.a, "ticket", subject="咨询", body="你好")["id"]
        self.f.cmd(self.support, "claim_ticket", id=t)
        old = self.f.cmd(self.support, "message", id=t, body="稍等")["seq"]
        self.rate(t, str(old), want=422)
        self.f.cmd(self.support, "unclaim_ticket", id=t)
        last = self.f.cmd(self.admin, "message", id=t, body="处理完毕")["seq"]
        self.f.cmd(self.a, "message", id=t, body="好的")
        self.f.cmd(self.admin, "end_ticket", id=t)
        self.rate(t, str(old), want=422)
        self.rate(t, str(last), stars=5, requested=False, solved=True, tag="", note="")
        self.contact(t, want=422)
        self.finish(t, None, None, want=422)
        self.assertEqual(
            self.desk()["items"][0]["responder"], self.me(self.admin)["user"]["id"]
        )
        self.f.cli("audit-support")

    def test_business_receipt_freeze_unread_restart_and_confirmation_guards(self):
        self.credit(self.a, 50)
        ref = {"type": "transfer", "id": self.move(self.a, "spot", 12)["id"]}
        t, seq = self.ticket(ref)
        proof = self.read(t)["caseReceipt"]
        wallets = self.me(self.a)["wallets"]
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="仅核对",
        )
        self.rate(t, seq)
        other = self.f.cmd(self.a, "ticket", receipt=ref, body="跟进")["id"]
        key = uuid.uuid4().hex
        r = self.contact(t, nonce=key)
        room = r["room"]
        self.assertEqual(len({t, other, room}), 3)
        self.assertTrue(self.read(room, self.support)["needsClaim"])
        self.read(room, self.b, 422)
        self.assertGreater(
            self.f.api("/tickets/inbox?include=" + room, self.a)["selected"]["unread"],
            0,
        )
        chat = self.read(room)
        self.assertEqual(chat["serviceQuality"]["status"], "contacted")
        self.assertIsNone(chat["caseReceipt"])
        self.assertEqual(len(chat["messages"]), 1)
        self.assertEqual(chat["messages"][0]["role"], "admin")
        self.assertNotIn("需进一步", str(chat["messages"]))
        self.assertEqual(self.read(t)["caseReceipt"], proof)
        self.f.cmd(self.admin, "unclaim_ticket", id=room, want=422)
        for actor in (self.admin, self.support, self.a):
            self.f.cmd(actor, "end_ticket", id=room, want=422)
        self.finish(t, None, None, want=422)
        self.f.cmd(self.a, "message", id=room, body="仍需帮助")
        last = str(self.f.cmd(self.admin, "message", id=room, body="已补充说明")["seq"])
        self.finish(t, room, chat["messages"][0]["cursor"], want=422)
        self.finish(t, room, last, token=self.b, want=422)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.contact(t, nonce=key), r)
        n = uuid.uuid4().hex
        done = self.finish(t, room, last, nonce=n)
        self.assertEqual(self.finish(t, room, last, nonce=n), done)
        self.finish(t, room, last, want=422)
        self.assertEqual(self.read(room)["state"], "closed")
        self.assertEqual(self.read(other)["state"], "open")
        self.assertEqual(self.read(t)["serviceQuality"]["status"], "confirmed")
        self.rate(room, last, want=422)
        self.assertEqual(self.me(self.a)["wallets"], wallets)
        self.f.cli("audit-support")

    def test_duplicate_calls_and_withdrawal_race(self):
        t, seq = self.ticket()

        def race(fn):
            with ThreadPoolExecutor(4) as ex:
                return list(ex.map(fn, range(4)))

        attempts = race(lambda _: self.rate(t, seq, want=(200, 422)))
        self.assertEqual(sum("operation" in r for r in attempts), 1)
        attempts = race(
            lambda i: (
                self.contact(t, want=(200, 422))
                if i % 2
                else self.finish(t, None, None, "withdrawn", want=(200, 422))
            )
        )
        self.assertEqual(sum("operation" in r for r in attempts), 1)
        q = self.read(t)["serviceQuality"]
        if q["room"]:
            self.assertEqual(q["status"], "contacted")
            self.finish(
                t,
                q["room"],
                self.read(q["room"])["messages"][-1]["cursor"],
                "withdrawn",
            )
        self.assertEqual(self.desk()["items"][0]["status"], "withdrawn")
        self.f.cli("audit-support")

    def test_paging_metrics_and_desk_filters(self):
        for i in range(4):
            t, seq = self.ticket()
            self.rate(t, seq, stars=i + 1, solved=i > 1, requested=i == 0)
            if i == 0:
                self.finish(t, None, None)
        page = self.desk("?limit=2")
        self.assertEqual(
            page["summary"],
            {
                "ratings": 4,
                "starSum": 10,
                "low": 2,
                "requested": 1,
                "solved": 2,
                "waiting": 0,
                "contacted": 0,
                "confirmed": 1,
                "withdrawn": 0,
            },
        )
        tail = self.desk("?limit=2&before=" + page["next"])
        self.assertIsNone(tail["next"])
        self.assertEqual(
            [r["stars"] for r in page["items"] + tail["items"]], [4, 3, 2, 1]
        )
        for lane, n in [
            ("low", 2),
            ("confirmed", 1),
            ("rated", 3),
            ("unsolved", 2),
            ("waiting", 0),
        ]:
            self.assertEqual(len(self.desk("?lane=" + lane)["items"]), n)
        self.assertEqual(self.desk("?responder=" + self.uid)["summary"]["ratings"], 0)
        for bad in [
            "lane=allx",
            "foo=1",
            "limit=0",
            "limit=51",
            "before=-1",
            "before=bad",
        ]:
            self.desk("?" + bad, want=422)
        self.f.cli("audit-support")

    def test_atomic_failure_and_tamper_detection(self):
        t, seq = self.ticket()
        self.rate(t, seq)
        with closing(
            sqlite3.connect(self.f.db, timeout=10, isolation_level=None)
        ) as db:
            db.execute(
                "CREATE TRIGGER break_callback BEFORE INSERT ON support_callbacks BEGIN SELECT RAISE(ABORT,'test'); END"
            )
            self.contact(t, want=(422, 500))
            self.assertEqual(
                db.execute("SELECT count(*) FROM tickets").fetchone(), (1,)
            )
            db.execute("DROP TRIGGER break_callback")
            room = self.contact(t)["room"]
            self.finish(t, room, self.read(room)["messages"][0]["cursor"])
            self.f.cli("audit-support")
            for tab in ("ratings", "callbacks", "confirmations"):
                with self.assertRaises(sqlite3.IntegrityError):
                    db.execute("DELETE FROM support_" + tab)
            self.f.stop()
            db.execute("DROP TRIGGER support_ratings_no_update")
            db.execute("UPDATE support_ratings SET note='被修改'")
        r = subprocess.run(
            [str(BIN), "audit-support"],
            check=False,
            env=self.f.env,
            capture_output=True,
        )
        self.assertNotEqual(r.returncode, 0)
        self.assertGreater(json.loads(r.stdout)["quality"], 0)
