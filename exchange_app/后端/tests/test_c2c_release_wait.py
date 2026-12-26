"""Seller worklists, buyer reminders, finality and merchant statistics on isolated HTTP servers."""

import sqlite3
import subprocess
import json
import unittest
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from email import policy
from email.parser import BytesParser
from threading import Barrier

from fixture import BIN
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_email_security import new_device
from test_ledger_recovery import command


def mature_payment(f, order):
    # Set up an aged payment on a disposable ledger. Keep all source timestamps consistent.
    # run_c2c_release_wait.py exercises the same window using the real production clock.
    with closing(sqlite3.connect(f.db,timeout=15)) as db, db:
        db.execute("BEGIN IMMEDIATE")
        guard = db.execute(
            "SELECT sql FROM sqlite_schema WHERE name='c2c_release_fixed_notice'"
        ).fetchone()[0]
        db.execute("DROP TRIGGER c2c_release_fixed_notice")
        db.execute(
            "UPDATE c2c_order_events SET at_ms=at_ms-310000 WHERE order_id=? AND state IN('pending','paid')",
            (order,),
        )
        db.execute(
            "UPDATE c2c_release_notices SET at_ms=at_ms-310000 WHERE order_id=? AND event='paid'",
            (order,),
        )
        db.execute(guard)


class ReleaseFollowup(AdHelpers):
    def setUp(self):
        super().setUp()
        self.seller, self.merchant_id = self.merchant("waiting-shop")
        self.buyer, self.buyer_id, self.login = self.user("waiting-buyer")
        self.ad_id = self.ad(self.seller, "7", rails=("bank", "alipay", "wechat"))

    def paid(self, rail="bank", buyer=None):
        buyer = buyer or self.buyer
        order = self.f.cmd(
            buyer, "p2p_order", ad=self.ad_id, quantity="2", channel=rail
        )["id"]
        self.f.cmd(
            buyer,
            "p2p_step",
            id=order,
            step="paid",
            payerReference="PRIVATE-OUTSIDE-REFERENCE",
        )
        return order

    def wait_info(self, order, who=None):
        return self.read(who or self.buyer, order)["releaseWait"]

    def args(self, order):
        w = self.wait_info(order)
        return dict(
            id=order, period=w["period"], previousReminder=w["previousReminder"]
        )

    def inbox(self, who, suffix=""):
        return self.f.api("/c2c/orders?state=release_inbox" + suffix, who)

    def profile(self):
        return self.f.api("/c2c/market?owner=" + self.merchant_id)["shop"]

    def test_rails_pagination_roles_mail_and_original_fiat_reference_privacy(self):
        other, _, _ = self.user("other-trader")
        buyers=[self.buyer,self.buyer,other]
        orders = [self.paid(rail,buyer) for rail,buyer in zip(("wechat","bank","alipay"),buyers)]
        first = self.inbox(self.seller, "&limit=1")
        self.assertEqual([r["id"] for r in first["items"]], orders[:1])
        self.assertTrue(self.me(self.seller)["releaseAttention"])
        self.assertFalse(self.me(self.buyer)["releaseAttention"])
        self.assertEqual(self.inbox(self.buyer)["items"], [])
        self.f.api(
            "/c2c/orders?state=release_inbox&before=" + first["next"], other, want=422
        )
        self.read(other, orders[0], 404)
        for token in (self.support, self.buyer):
            self.f.api("/c2c/release-queue", token, want=403)
        self.f.api("/c2c/release-queue", want=401)
        all_waiting = self.f.api("/c2c/release-queue?limit=1", self.admin)
        self.assertEqual(all_waiting["items"][0]["order"], orders[0])
        self.assertNotIn("PRIVATE", str(all_waiting))
        for order,buyer in zip(orders,buyers):
            self.wait_for(
                lambda: self.wait_info(order, self.seller)["items"][0]["delivery"][
                    "state"
                ]
                == "sent"
            )
            self.assertNotIn("delivery", self.wait_info(order,buyer)["items"][0])
            self.assertEqual(
                self.wait_info(order, self.admin)["items"][0]["delivery"]["transport"],
                "local-mailbox",
            )
            with closing(sqlite3.connect(self.f.db)) as db:
                mail_id = db.execute(
                    "SELECT mail_id FROM c2c_release_notices WHERE order_id=?", (order,)
                ).fetchone()[0]
            letter = BytesParser(policy=policy.default).parsebytes(
                (self.f.path / "mailbox" / (mail_id + ".eml")).read_bytes()
            )
            self.assertEqual(
                str(letter["To"]), self.f.api("/auth/security", self.seller)["email"]
            )
            self.assertIn(order, letter.get_content())
            for secret in ("PRIVATE-OUTSIDE", "private-payout", "验证码 "):
                self.assertNotIn(secret, letter.get_content())
        self.f.release(self.seller, orders[0])
        tail = self.inbox(self.seller, "&limit=3&before=" + first["next"])
        self.assertEqual([r["id"] for r in tail["items"]], orders[1:])
        mixed = self.f.api(
            "/c2c/release-queue?after=" + all_waiting["next"], self.admin
        )
        self.assertEqual([r["order"] for r in mixed["items"]], orders[1:])
        self.f.api(
            "/c2c/orders/"
            + orders[0]
            + "?releaseBefore="
            + self.wait_info(orders[1])["items"][0]["seq"],
            self.buyer,
            want=422,
        )
        self.assertFalse(self.wait_info(orders[0])["active"])
        self.assertEqual(self.profile()["timings30d"]["release"]["samples"], 1)
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_two_servers_one_version_device_change_and_lost_ack(self):
        oid = self.paid()
        args = self.args(oid)
        self.f.cmd(self.buyer, "c2c_release_remind", want=429, **args)
        self.f.cmd(self.seller, "c2c_release_remind", want=422, **args)
        mature_payment(self.f, oid)
        nonces = [uuid.uuid4().hex for _ in range(8)]
        with second_service(self.f) as peer, ThreadPoolExecutor(8) as pool:
            gate = Barrier(8)

            def submit(i):
                gate.wait(10)
                return (peer if i % 2 else self.f).cmd(
                    self.buyer,
                    "c2c_release_remind",
                    nonce=nonces[i],
                    want=(200, 409),
                    **args,
                )

            answers = list(pool.map(submit, range(8)))
            winners = [i for i, a in enumerate(answers) if "reminder" in a]
            self.assertEqual(len(winners), 1)
            i = winners[0]
            self.assertEqual(
                peer.cmd(self.buyer, "c2c_release_remind", nonce=nonces[i], **args),
                answers[i],
            )
            lookup = dict(action="release_remind", target=oid)
            self.assertEqual(
                self.f.api("/c2c/operations/receipt", self.buyer, lookup, nonces[i])[
                    "item"
                ],
                answers[i],
            )
            self.assertEqual(
                self.f.api("/c2c/operations/receipt", self.seller, lookup, nonces[i])[
                    "status"
                ],
                "missing",
            )
        self.f.cmd(self.buyer, "c2c_release_remind", want=429, **self.args(oid))
        first = self.f.api("/c2c/orders/" + oid + "?limit=1", self.buyer)["releaseWait"]
        self.assertEqual(first["items"][0]["event"], "remind")
        second = self.f.api(
            "/c2c/orders/" + oid + "?releaseBefore=" + first["next"], self.buyer
        )["releaseWait"]
        self.assertEqual([n["event"] for n in second["items"]], ["paid"])
        device = new_device()
        proof = self.f.email_proof("device", self.login, device)
        auth = self.f.api("/login", data={**self.login, **proof}, device=device)[
            "token"
        ]
        self.f.api("/c2c/orders/" + oid, self.buyer, want=401)
        self.f.api(
            "/command",
            self.buyer,
            {"kind": "c2c_release_remind", **args},
            nonces[i],
            want=401,
        )
        self.assertEqual(
            self.f.api(
                "/c2c/operations/receipt", auth, lookup, nonces[i], device=device
            )["item"],
            answers[i],
        )
        self.assertEqual(self.wallet(self.seller, "merchant_bond", field="held"), 100)
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_appeal_suspends_queue_resumption_invalidates_reminder_and_challenge(self):
        oid = self.paid()
        args = self.args(oid)
        nonce = uuid.uuid4().hex
        proof = self.f.release_proof(self.seller, oid, nonce)
        review = self.f.cmd(
            self.buyer,
            "p2p_step",
            id=oid,
            step="dispute",
            issue="release_delay",
            reason="请核对付款",
        )
        self.assertEqual(self.inbox(self.seller)["items"], [])
        self.f.cmd(self.buyer, "c2c_release_remind", want=422, **args)
        self.read(self.support, oid, 404)
        self.f.cmd(self.support, "claim_ticket", id=review["ticket"])
        self.assertIn("delivery", self.wait_info(oid, self.support)["items"][0])
        self.f.cmd(self.support, "unclaim_ticket", id=review["ticket"])
        self.read(self.support, oid, 404)
        self.f.cmd(
            self.buyer,
            "c2c_appeal_withdraw",
            id=oid,
            review=review["review"],
            restore="paid",
        )
        after = self.wait_info(oid)
        self.assertTrue(after["resumed"] and after["active"])
        self.assertNotEqual(after["period"], args["period"])
        self.assertEqual([n["event"] for n in after["items"]], ["resumed", "paid"])
        self.f.cmd(self.buyer, "c2c_release_remind", want=409, **args)
        self.f.cmd(
            self.seller,
            "p2p_step",
            id=oid,
            step="release",
            nonce=nonce,
            verification=proof,
            want=422,
        )
        self.assertEqual(self.wallet(self.buyer), 0)
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_atomic_notifications_escrow_release_projection_and_audit(self):
        oid = self.f.cmd(
            self.buyer, "p2p_order", ad=self.ad_id, quantity="2", channel="bank"
        )["id"]
        nonce = uuid.uuid4().hex
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "CREATE TRIGGER fixture_notice BEFORE INSERT ON c2c_release_notices BEGIN SELECT RAISE(ABORT,'fixture'); END"
            )
        self.f.cmd(self.buyer, "p2p_step", id=oid, step="paid", nonce=nonce, want=500)
        self.assertEqual(self.read(self.buyer, oid)["state"], "pending")
        self.assertEqual(self.inbox(self.seller)["items"], [])
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER fixture_notice")
            db.execute(
                "CREATE TRIGGER fixture_timing BEFORE INSERT ON c2c_timing_days BEGIN SELECT RAISE(ABORT,'fixture'); END"
            )
        self.f.cmd(self.buyer, "p2p_step", id=oid, step="paid", nonce=nonce)
        release = uuid.uuid4().hex
        proof = self.f.release_proof(self.seller, oid, release)
        self.f.cmd(
            self.seller,
            "p2p_step",
            id=oid,
            step="release",
            verification=proof,
            nonce=release,
            want=500,
        )
        self.assertTrue(self.wait_info(oid)["active"])
        self.assertEqual(self.wallet(self.buyer), 0)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER fixture_timing")
        self.f.cmd(
            self.seller,
            "p2p_step",
            id=oid,
            step="release",
            verification=proof,
            nonce=release,
        )
        self.assertEqual(self.wallet(self.buyer), 2)
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute("UPDATE c2c_release_notices SET at_ms=0")
            db.execute("UPDATE c2c_timing_days SET samples=samples+1")
        audit = self.audit()
        self.assertEqual(audit["summary"]["releaseNoticeDifferences"], 1)
        self.assertIn("merchant_trade_timing", audit["items"][0]["checks"])
        key = self.f.path / "fixture.agekey"
        recipient = command(self.f, "ledger-recovery-key", key)["recipient"]
        command(
            self.f, "backup-ledger", recipient, self.f.path / "bad-archive", ok=False
        )

    def test_lost_smtp_ack_retries_with_same_message_id_after_restart(self):
        import socketserver
        from threading import Thread
        from test_mail_transport import Relay, certificate

        f = self.f
        original = f.env.copy()

        class DropFirstAck(list):
            def append(self, message):
                super().append(message)
                if len(self) == 1:
                    raise ConnectionResetError("fixture dropped acknowledgement")

        with socketserver.ThreadingTCPServer(("127.0.0.1", 0), Relay) as relay:
            relay.daemon_threads = True
            relay.mode = "implicit"
            relay.context = certificate(f.path)
            relay.messages = DropFirstAck()
            relay.received_plaintext = False
            worker = Thread(target=relay.serve_forever, daemon=True)
            worker.start()
            try:
                f.stop()
                f.env = {
                    **original,
                    "EXCHANGE_SMTP_HOST": "localhost",
                    "EXCHANGE_SMTP_TLS": "implicit",
                    "EXCHANGE_SMTP_PORT": str(relay.server_address[1]),
                    "EXCHANGE_MAIL_FROM": "escrow@integration.test",
                    "EXCHANGE_SMTP_CA_FILE": str(f.path / "root.crt"),
                }
                f.start()
                oid = self.paid()

                def delivery():
                    return self.wait_info(oid, self.seller)["items"][0]["delivery"]

                self.wait_for(
                    lambda: len(relay.messages) == 1 and delivery()["state"] == "queued"
                )
                f.stop()
                f.start()
                self.wait_for(lambda: delivery()["state"] == "sent", 18)
                self.assertEqual(
                    (delivery()["transport"], delivery()["attempts"]), ("smtp", 2)
                )
                messages = [
                    BytesParser(policy=policy.default).parsebytes(raw)
                    for raw in relay.messages
                ]
                self.assertEqual(len(messages), 2)
                self.assertTrue(
                    str(messages[0]["Message-ID"]).endswith("@notify.exchange.invalid>")
                )
                self.assertEqual(messages[0]["Message-ID"], messages[1]["Message-ID"])
                self.assertEqual(messages[0].get_content(), messages[1].get_content())
                self.assertIn(oid, messages[0].get_content())
                self.assertFalse(relay.received_plaintext)
                self.assertEqual(self.wallet(self.buyer), 0)
                self.assertEqual(self.audit()["summary"]["mismatches"], 0)
            finally:
                f.stop()
                f.env = original
                f.start()
                relay.shutdown()
                worker.join(3)

    def test_payment_deadline_keeps_escrow_and_freeze_retires_queued_notices(self):
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("""CREATE TRIGGER fixture_hold_mail AFTER INSERT ON c2c_release_notices BEGIN
                UPDATE c2c_release_notices SET ready_ms=NEW.ready_ms+600000 WHERE seq=NEW.seq; END""")
        oid = self.paid()
        mature_payment(self.f, oid)
        self.f.cmd(self.buyer, "c2c_release_remind", **self.args(oid))
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE p2p_orders SET deadline=deadline-7200 WHERE id=?", (oid,)
            )
        self.f.stop()
        self.f.start()
        self.assertTrue(self.wait_info(oid)["active"])
        self.assertEqual(self.wallet(self.buyer), 0)
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.merchant_id,
            field="frozen",
            value=True,
            reason="核收风险复核",
        )
        self.wait_for(lambda: self.read(self.buyer, oid)["state"] == "disputed")
        self.assertEqual(self.f.api("/c2c/release-queue", self.admin)["items"], [])
        self.assertEqual(
            [n["delivery"]["state"] for n in self.wait_info(oid, self.admin)["items"]],
            ["obsolete", "obsolete"],
        )
        self.assertFalse(self.wait_info(oid)["active"])
        self.assertEqual(self.read(self.buyer, oid)["destination"], "escrow")
        self.assertNotIn("timings30d", self.profile() or {})
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_missing_followup_projection_is_not_treated_as_a_legacy_ledger(self):
        self.paid()
        copy = self.f.path / "missing-notices.sqlite3"
        with (
            closing(sqlite3.connect(self.f.db)) as src,
            closing(sqlite3.connect(copy)) as db,
        ):
            src.backup(db)
            for table in (
                "c2c_release_notices",
                "c2c_release_periods",
                "c2c_timing_days",
                "c2c_merchant_timings",
                "c2c_release_epoch",
            ):
                db.execute("DROP TABLE " + table)
            db.commit()
        env = {**self.f.env, "EXCHANGE_DB": str(copy)}
        result = subprocess.run(
            [BIN, "audit-c2c"], env=env, capture_output=True, text=True, timeout=10
        )
        records = [json.loads(s) for s in result.stdout.splitlines()]
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(records[-1]["summary"]["releaseNoticeDifferences"], 1)
        self.assertTrue(
            any(
                "release_followup_schema" in r.get("account", {}).get("checks", [])
                for r in records
            )
        )
        restart = subprocess.run(
            [BIN, "init-staff"], env=env, capture_output=True, text=True, timeout=15
        )
        self.assertNotEqual(restart.returncode, 0)
        with closing(sqlite3.connect(copy)) as db:
            self.assertEqual(
                db.execute(
                    "SELECT count(*) FROM sqlite_schema WHERE name='c2c_release_notices'"
                ).fetchone(),
                (0,),
            )
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_maker_as_buyer_has_only_payment_timing_and_seller_must_confirm(self):
        self.credit(self.buyer, 15)
        listing = self.ad(self.seller, "7", side="buy", rails=("wechat",))
        oid = self.f.cmd(
            self.buyer,
            "p2p_order",
            ad=listing,
            quantity="2",
            channel="wechat",
            payment="private-wallet",
        )["id"]
        self.f.cmd(self.seller, "p2p_step", id=oid, step="paid")
        self.assertEqual([r["id"] for r in self.inbox(self.buyer)["items"]], [oid])
        self.assertEqual(self.inbox(self.seller)["items"], [])
        self.assertNotIn("timings30d", self.profile())
        self.f.release(self.buyer, oid)
        r = self.read(self.buyer, oid)
        event = {e["action"]: e["at"] for e in r["events"]}
        self.assertEqual(
            self.profile()["timings30d"],
            {"pay": {"averageMs": event["paid"] - event["create"], "samples": 1}},
        )
        self.f.stop()
        self.f.start()
        self.assertFalse(self.wait_info(oid)["active"])
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)


if __name__ == "__main__":
    unittest.main()
