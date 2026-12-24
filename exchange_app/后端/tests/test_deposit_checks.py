"""Only verified receipts for the owner can change a deposit inquiry."""

import json
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from urllib.parse import urlencode

import test_c2c_express as base
from native_fixture import NativeFixture
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def lookup(txid, network="ERC20", asset="USDT"):
    return {"type": "deposit_check", "id": f"{network}:{asset}:{txid}"}


class DepositChecks(base.ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.uid, _ = self.user("check-a")
        self.b, self.bid, _ = self.user("check-b")
        self.raw = self.uid.replace("-", "").ljust(40, "0")
        self.f.allocate(self.a, "ERC20", self.raw)
        self.tx = self.f.transfer_event("ERC20", self.raw, 25)
        self.key = lookup(self.tx)

    def preview(self, key=None, who=None, want=200):
        return self.f.api("/tickets/receipt", who or self.a, key or self.key, want=want)

    def start(self, key=None, who=None, want=200):
        return self.f.cmd(
            who or self.a,
            "ticket",
            receipt=key or self.key,
            body="请帮忙查账",
            want=want,
        )

    def room(self, tid, who=None, want=200):
        return self.f.api("/tickets/" + tid + "/messages", who or self.a, want=want)

    def history(self, who=None, want=200, **params):
        return self.f.api(
            "/tickets/records?" + urlencode({"type": "deposit_check", **params}),
            who or self.a,
            want=want,
        )

    def test_owner_only_and_live_after_verification(self):
        before = self.preview()["current"]
        self.assertEqual(
            (before["state"], before["lines"], before["matched"], before["amount"]),
            ("unmatched", [], 0, "0"),
        )
        self.assertEqual(self.history()["items"], [])
        self.preview(who=self.b, want=422)
        self.start(who=self.b, want=422)
        self.preview(who=self.support, want=422)
        tid = self.start()["id"]
        self.assertEqual(self.wallet(self.a), 0)
        self.assertIsNone(self.room(tid, self.support)["caseReceipt"])
        self.room(tid, self.b, want=422)
        self.f.cmd(self.support, "claim_ticket", id=tid)
        self.f.allocate(self.b, "ERC20", self.bid.replace("-", "").ljust(40, "0"))
        self.assertIsNone(self.preview(who=self.b)["ticket"])
        self.assertNotEqual(self.start(who=self.b)["id"], tid)
        self.f.verify(self.b, "ERC20", self.tx, want=422)
        self.assertEqual(self.f.verify(self.a, "ERC20", self.tx)["new"], 1)
        self.assertEqual(self.f.verify(self.a, "ERC20", self.tx)["new"], 0)
        for who in (self.a, self.support, self.admin):
            room = self.room(tid, who)
            self.assertNotIn("checkProof", json.dumps(room))
            card = room["caseReceipt"]
            self.assertEqual(card["initial"], before)
            now = card["current"]
            self.assertEqual(
                (now["amount"], now["matched"], now["lines"][0]["index"], now["state"]),
                ("25", 1, 3, "credited"),
            )
        self.assertEqual(self.preview(who=self.b)["current"], before)
        self.assertEqual(
            self.preview(lookup(self.tx, asset="ETH"))["current"]["matched"], 0
        )
        self.assertEqual((self.wallet(self.a), self.wallet(self.b)), (25, 0))
        self.assertEqual(self.history()["items"][0]["amount"], "25")
        self.assertEqual(self.history(self.b)["items"][0]["amount"], "0")
        self.f.cli("audit-support")
        self.f.cli("audit-wallets")

    def test_pagination_deduplication_and_concurrent_submission(self):
        nonce = uuid.uuid4().hex

        def send(f):
            return f.cmd(
                self.a, "ticket", receipt=self.key, body="查询到账", nonce=nonce
            )

        with second_service(self.f) as peer, ThreadPoolExecutor(4) as pool:
            answers = list(pool.map(send, [self.f, peer] * 2))
        tid = answers[0]["id"]
        self.assertTrue(all(result == answers[0] for result in answers))
        self.assertEqual(len(self.room(tid)["messages"]), 1)
        self.assertTrue(self.start()["reused"])
        other = lookup("0x" + "aa" * 32)
        self.start(other)
        self.f.cmd(self.a, "end_ticket", id=tid)
        self.assertNotEqual(self.start()["id"], tid)
        page = self.history(limit=1)
        self.assertEqual(page["items"][0]["key"], self.key)
        nxt = page["next"]
        self.assertTrue(nxt)
        last = self.history(before=nxt, limit=1)
        self.assertEqual(last["items"][0]["key"], other)
        self.assertIsNone(last["next"])
        self.history(self.b, before=nxt, want=422)
        self.history(self.support, want=422)
        self.history(before=nxt, reference=self.tx, want=422)
        for search in (self.tx, self.key["id"]):
            self.assertEqual(self.history(reference=search)["items"], page["items"])
        self.assertEqual(self.history(self.b, reference=self.tx)["items"], [])
        self.f.cli("audit-support")

    def test_rejects_untrusted_evidence_and_detects_snapshot_edits(self):
        for key in (
            {**self.key, "amount": "9900"},
            {**self.key, "index": 3},
            {**self.key, "network": "ERC20"},
            lookup(self.tx.upper()),
            lookup(self.tx[2:]),
            lookup(self.tx, asset="BNB"),
            lookup(self.tx + "0"),
            lookup("a" * 64, "TRC20"),
            lookup("1" * 64, "SOL", "SOL"),
        ):
            self.preview(key, want=422)
            self.start(key, want=422)
        self.assertEqual(self.history()["items"], [])
        tid = self.start()["id"]
        copy = str(self.f.db) + ".tampered"
        with (
            closing(sqlite3.connect(self.f.db)) as src,
            closing(sqlite3.connect(copy)) as dst,
            dst,
        ):
            src.backup(dst)
            dst.execute(
                "UPDATE support_cases SET snapshot=json_set(snapshot,'$.amount','25') WHERE ticket=?",
                (tid,),
            )
        command(self.f, "audit-support", db=copy, ok=False)
        self.f.cli("audit-support")

    def test_native_dust_review_and_multiple_outputs(self):
        native = NativeFixture(self.f)
        self.addCleanup(native.close)
        for network, asset, units in [
            ("BSC", "BNB", 1),
            ("SOL", "SOL", 2500000000),
            ("BTC", "BTC", 1000000),
        ]:
            addr = native.assign(self, self.a, network, "check-" + network)
            extras = None
            if network == "BTC":
                peer = native.assign(self, self.b, network, "check-peer")
                extras = [(addr, units)] * 7 + [(peer, 2 * units)]
            tx = native.create(network, addr, units, auto=False, extra=extras)
            key = lookup(tx, network, asset)
            tid = self.start(key)["id"]
            if network == "BTC":
                self.f.verify(self.a, network, tx, want=422)
                self.assertEqual(self.preview(key)["current"]["state"], "unmatched")
                native.heights[network] += 5
            self.f.verify(self.a, network, tx)
            facts = self.room(tid)["caseReceipt"]["current"]
            self.assertEqual(facts["asset"], asset)
            if network == "BTC":
                self.assertEqual(
                    (facts["matched"], len(facts["lines"]), facts["amount"]),
                    (8, 6, "0.08"),
                )
                self.assertTrue(all(r["index"] < 8 for r in facts["lines"]))
            if network == "SOL":
                self.assertEqual(facts["amount"], "2.5")
            if network == "BSC":
                self.assertEqual(
                    (facts["state"], facts["remainderCount"]), ("remainder", 1)
                )
                with closing(sqlite3.connect(self.f.db)) as db, db:
                    db.execute(
                        "INSERT INTO native_account_holds(network,uid,height) VALUES('BSC',?,1)",
                        (self.uid,),
                    )
                self.assertTrue(self.preview(key)["current"]["chainReview"])
        self.f.allocate(self.a, "TRC20", self.raw)
        tx = self.f.transfer_event("TRC20", self.raw, "7.125")
        trc = lookup(tx, "TRC20")
        self.start(trc)
        self.f.verify(self.a, "TRC20", tx)
        self.assertEqual(self.preview(trc)["current"]["amount"], "7.125")
        self.f.cli("audit-support")
