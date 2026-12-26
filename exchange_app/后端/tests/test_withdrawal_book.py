import hashlib
import json
import sqlite3
import time
import uuid
from contextlib import closing
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal
from threading import Barrier

import test_withdrawals as payout
from payout_fixture import DEST, SOURCE
from test_c2c_incoming import second_service
from test_platform import PlatformCase
from withdrawal_book_fixture import BASE, change, entry, operation, proof, settings


class AddressBook(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        payout.Withdrawals.setUp(self)

    term = payout.Withdrawals.term
    challenge = payout.Withdrawals.challenge
    mail_code = payout.Withdrawals.proof

    def test_immutable_receipts_scope_current_device_and_racing_versions(self):
        f, t = self.f, self.user1
        a = dict(action="add", revision=0, entry=entry(DEST))
        n = operation()
        challenge = proof(f, t, a, n)
        f.api(
            BASE + "/confirm",
            t,
            dict(terms=a, **{**challenge, "code": "abc"}),
            n,
            want=422,
        )
        f.api(
            BASE + "/confirm",
            t,
            dict(terms={**a, "entry": entry(DEST, label="变更")}, **challenge),
            n,
            want=422,
        )
        f.api(BASE + "/receipt", t, a, n, device="0" * 64, want=401)
        with second_service(f) as peer, ThreadPoolExecutor(2) as clients:
            gate = Barrier(2)

            def confirm(server):
                gate.wait(5)
                return server.api(BASE + "/confirm", t, dict(terms=a, **challenge), n)

            receipts = list(clients.map(confirm, (f, peer)))
            self.assertEqual(receipts[0], receipts[1])
            first = receipts[0]
            self.assertEqual(first["policy"]["revision"], 1)
            self.assertEqual(first["entry"]["address"], DEST.lower())
            b = dict(
                action="edit",
                revision=1,
                id=first["entry"]["id"],
                entry=entry(DEST, label="新版"),
            )
            c = settings(1, True, 72)
            nb, nc = operation(), operation()
            cb, cc = proof(f, t, b, nb), proof(f, t, c, nc)

            def edit(args):
                server, terms, nonce, verify = args
                gate.wait(5)
                return server.api(
                    BASE + "/confirm",
                    t,
                    dict(terms=terms, **verify),
                    nonce,
                    want=(200, 422),
                )

            results = list(clients.map(edit, [(f, b, nb, cb), (peer, c, nc, cc)]))
            self.assertEqual(sum("error" in r for r in results), 1)
            self.assertEqual(f.api(BASE, t)["policy"]["revision"], 2)
        self.assertEqual(
            f.api(BASE + "/confirm", t, dict(terms=a, challenge="", code=""), n), first
        )
        f.api(
            BASE + "/receipt", t, {**a, "entry": entry(DEST, label="别名")}, n, want=422
        )
        other, _, _ = self.user("book-other")
        self.assertEqual(f.api(BASE, other)["items"], [])
        self.assertIsNone(f.api(BASE + "/receipt", other, a, n)["item"])
        self.assertEqual(f.api(BASE + "/history", other)["items"], [])
        f.api(BASE + "/challenge", self.admin, settings(0, True), operation(), want=422)
        history = f.api(BASE + "/history", t)["items"]
        self.assertEqual([x["policy"]["revision"] for x in history], [2, 1])
        f.stop()
        f.start()
        self.assertEqual(f.api(BASE + "/history", t)["items"], history)
        self.assertEqual(
            f.api("/withdrawals/reconciliation", self.admin)["summary"]["mismatches"], 0
        )

    def test_checked_when_sending_freezing_and_issuing_payment_and_can_cancel(self):
        f, t = self.f, self.user1
        pending = self.challenge()
        confirm = "/withdrawals/" + pending["item"]["id"] + "/confirm"
        add = dict(revision=0, action="add", entry=entry(DEST, asset="ETH"))
        first = change(f, t, add)
        change(f, t, settings(1, True))
        f.api(confirm, t, self.mail_code(pending), want=422)
        self.assertEqual(self.wallet(t), 80)
        self.assertEqual(
            f.api(BASE + "?pick=true&asset=USDT&network=ERC20", t)["items"], []
        )
        a = dict(revision=2, action="add", entry=entry(DEST, asset="*"))
        universal = change(f, t, a)
        self.assertEqual(
            [
                x["id"]
                for x in f.api(BASE + "?pick=true&asset=USDT&network=ERC20", t)["items"]
            ],
            [universal["entry"]["id"]],
        )
        self.assertEqual(
            f.api(BASE + "?pick=true&asset=BNB&network=BSC", t)["items"], []
        )
        r = f.api(confirm, t, self.mail_code(pending))
        expected = r["addressAuthorization"]
        self.assertEqual(
            (expected["entry"], expected["assetScope"], expected["revision"]),
            (universal["entry"]["id"], "*", 3),
        )
        self.assertEqual(
            self.wallet(t, "withdrawal", field="held"), Decimal("12.845678")
        )
        change(f, t, dict(action="remove", revision=3, id=universal["entry"]["id"]))
        base = "/withdrawals/" + r["id"]
        f.api(
            base + "/prepare", self.admin, dict(action="approve", revision=0), want=422
        )
        self.assertEqual(f.api(base, t)["item"]["addressAuthorization"], expected)
        f.api(base + "/decision", t, dict(action="cancel"))
        self.assertEqual(self.wallet(t), 80)
        self.assertEqual(self.wallet(t, "withdrawal", field="held"), 0)
        report = f.api("/withdrawals/reconciliation", self.admin)["summary"]
        self.assertEqual(
            (
                report["addressReceipts"],
                report["addressDifferences"],
                report["mismatches"],
            ),
            (1, 0, 0),
        )
        self.assertEqual(f.api(BASE, t)["items"][0]["id"], first["entry"]["id"])

        with closing(sqlite3.connect(f.db)) as archived:
            for table in ("withdrawal_book_receipts", "withdrawal_book_changes"):
                with self.assertRaisesRegex(sqlite3.IntegrityError, "immutable"):
                    archived.execute(
                        "INSERT OR REPLACE INTO "
                        + table
                        + " SELECT * FROM "
                        + table
                        + " LIMIT 1"
                    )
                archived.rollback()

    def test_new_address_delays_and_disable_hold_persist_across_restart(self):
        f, t = self.f, self.user1
        a = change(f, t, dict(revision=0, action="add", entry=entry(DEST, asset="*")))[
            "entry"
        ]
        b = change(
            f,
            t,
            dict(
                revision=1,
                action="edit",
                id=a["id"],
                entry=entry(DEST, asset="*", label="重命名"),
            ),
        )["entry"]
        self.assertEqual(b["listedAt"], a["listedAt"])
        p = change(f, t, settings(2, True, 48))
        self.assertEqual(p["policy"]["lockHours"], 48)
        self.assertIn("锁定", self.challenge(want=422)["error"])
        c = change(f, t, settings(3, False))
        remain = c["policy"]["holdUntil"]
        self.assertEqual(remain, c["at"] + 48 * 3600)
        change(f, t, settings(4, True, 24))
        self.assertIn("保护期", self.challenge(want=422)["error"])
        f.stop()
        f.start()
        self.assertEqual(f.api(BASE, t)["policy"]["holdUntil"], remain)
        self.assertEqual(f.api("/withdrawals", t)["addressPolicy"]["holdUntil"], remain)
        self.assertEqual(self.wallet(t), 80)
        self.assertEqual(
            f.api("/withdrawals/reconciliation", self.admin)["summary"]["mismatches"], 0
        )

    def test_invalid_network_address_custody_and_device_switch_revoke_unused_code(self):
        f, t = self.f, self.user1
        a = dict(action="add", revision=0, entry=entry(DEST))
        for fields in [
            entry(DEST, network="TRC20"),
            entry(DEST, asset="BTC"),
            entry(SOURCE),
            entry("0x" + "0" * 40),
            entry(DEST, label="a\nb"),
            entry("11111111111111111111111111111111", network="SOL", asset="SOL"),
        ]:
            f.api(BASE + "/challenge", t, {**a, "entry": fields}, operation(), want=422)
        f.api(BASE + "/challenge", t, {**a, "unexpected": True}, operation(), want=422)
        n = operation()
        q = proof(f, t, a, n)
        device = operation() + operation()
        new = f.api(
            "/login",
            data={
                **self.credentials,
                **f.email_proof("device", self.credentials, device),
            },
            device=device,
        )["token"]
        f.api(BASE + "/confirm", t, dict(terms=a, **q), n, want=401)
        f.api(BASE + "/confirm", new, dict(terms=a, **q), n, device=device, want=422)
        self.assertEqual(f.api(BASE, new, device=device)["policy"]["revision"], 0)

    def test_existing_200_entry_book_mature_addresses_keyset_and_edit_at_capacity(self):
        # A long-lived book with pruned verification emails. All new changes and
        # the funded withdrawal below go through the normal current-device API.
        f, t = self.f, self.user1
        past = int(time.time()) - 5 * 86400
        with closing(sqlite3.connect(f.db)) as d, d:
            d.execute("PRAGMA foreign_keys=ON")
            d.execute(
                "INSERT INTO withdrawal_book_settings VALUES(?,200,0,0,0)", (self.uid,)
            )
            first = None
            for i in range(200):
                nonce, cid, eid = operation(), str(uuid.uuid4()), str(uuid.uuid4())
                row = entry(
                    DEST.lower() if i == 0 else "0x" + format(0x1000 + i, "040x"),
                    label="地址 " + str(i),
                )
                terms = dict(action="add", revision=i, entry=row)
                sig = hashlib.sha256(
                    json.dumps(
                        terms, sort_keys=True, ensure_ascii=False, separators=(",", ":")
                    ).encode()
                ).hexdigest()
                seq = d.execute(
                    "INSERT INTO withdrawal_book_entries(id,uid,network,asset,address,label,listed_at) VALUES(?,?,?,?,?,?,?)",
                    (
                        eid,
                        self.uid,
                        row["network"],
                        row["asset"],
                        row["address"],
                        row["label"],
                        past + i,
                    ),
                ).lastrowid
                item = dict(id=eid, seq=seq, listedAt=past + i, removed=False, **row)
                if i == 0:
                    first = item
                result = dict(
                    owner=self.uid,
                    operation=nonce,
                    action="add",
                    at=past + i,
                    policy=dict(
                        enabled=False, lockHours=0, revision=i + 1, holdUntil=0
                    ),
                    entry=item,
                )
                d.execute(
                    "INSERT INTO withdrawal_book_changes(uid,revision,nonce,fingerprint,entry_id,result,at,generation,challenge) VALUES(?,?,?,?,?,?,?,1,?)",
                    (
                        self.uid,
                        i + 1,
                        nonce,
                        sig,
                        eid,
                        json.dumps(result),
                        past + i,
                        cid,
                    ),
                )
        change(f, t, settings(200, True, 72))
        page = f.api(BASE + "?network=ERC20&asset=USDT&pick=true", t)
        self.assertEqual((page["listedCount"], page["maxListed"]), (200, 200))
        seen = []
        while True:
            seen.extend(r["id"] for r in page["items"])
            if not page["next"]:
                break
            page = f.api(
                BASE
                + "?before="
                + str(page["next"])
                + "&network=ERC20&asset=USDT&pick=true",
                t,
            )
        self.assertEqual(len(seen), len(set(seen)))
        self.assertEqual(len(seen), 200)
        result = f.api(BASE + "?search=0x" + DEST[2:].upper(), t)["items"]
        self.assertEqual([x["id"] for x in result], [first["id"]])
        f.api(
            BASE + "/challenge",
            t,
            dict(revision=201, action="add", entry=entry("0x" + "1a" * 20)),
            operation(),
            want=422,
        )
        updated = change(
            f,
            t,
            dict(
                revision=201,
                action="edit",
                id=first["id"],
                entry=entry(DEST, label="新备注"),
            ),
        )
        self.assertEqual(updated["entry"]["listedAt"], first["listedAt"])
        q = self.challenge()
        r = f.api("/withdrawals/" + q["item"]["id"] + "/confirm", t, self.mail_code(q))
        self.assertEqual(
            (
                r["addressAuthorization"]["listedAt"],
                r["addressAuthorization"]["lockHours"],
            ),
            (past, 72),
        )
        self.assertEqual(
            f.api("/withdrawals/reconciliation", self.admin)["summary"][
                "addressDifferences"
            ],
            0,
        )
