"""Upgrade an active LAN installation using the ordinary customer and staff flows."""

import re
import socket
import sqlite3
import subprocess
import time
import unittest
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from copy import copy

from fixture import BIN, Instance
from signed_device import SignedClient
import test_c2c
import test_withdrawals
from native_fixture import NativeFixture
from payout_fixture import PayoutRPC
from test_c2c_incoming import second_service


def upgrade(client, account):
    assert client.api("/login", data=account) == {"step": "verify_device"}
    return client.api("/login", data={**account, **client.email("device", account)})[
        "token"
    ]


def marker(f):
    with closing(sqlite3.connect(f.db)) as db:
        return db.execute("PRAGMA application_id").fetchone()[0]


def balances(f):
    with closing(sqlite3.connect(f.db)) as db:
        return db.execute("SELECT * FROM wallets ORDER BY uid,wallet,asset").fetchall()


class ReleaseDevicePolicy(unittest.TestCase):
    def test_existing_withdrawal_authorizations_and_device_change_hold(self):
        with ExitStack() as stack:
            f = stack.enter_context(Instance(legacy_lan=True))
            native = stack.enter_context(closing(NativeFixture(f)))
            stack.enter_context(closing(PayoutRPC(f, native)))
            legacy = copy(f)
            signed = copy(f)
            signed.signature_required = True
            cases = []
            for label, client in [("old", legacy), ("signed", signed)]:
                case = test_withdrawals.Withdrawals()
                case.f = client
                case.user1, case.uid, account = case.user("release-withdrawal-" + label)
                case.credit(case.user1, 80, net="TRC20")
                pending = case.challenge()
                cases.append((case, account, pending["item"], case.proof(pending)))
            old, account, first, old_code = cases[0]
            modern, _, second, signed_code = cases[1]
            admin = legacy.api("/login", data=f.staff["平台管理员"])["token"]
            before = balances(f)
            f.stop()
            f.legacy_lan = False
            f.start()
            self.assertEqual(
                old.action(first, "confirm", old_code, old.user1, 403)["code"],
                "DEVICE_SIGNATURE_REQUIRED",
            )
            self.assertEqual(before, balances(f))
            result = modern.action(second, "confirm", signed_code, modern.user1)
            self.assertEqual(result["state"], "review")
            self.assertEqual(
                modern.action(second, "confirm", signed_code, modern.user1), result
            )
            self.assertEqual(
                old.action(second, "decision", {"action": "approve"}, admin, 403)[
                    "code"
                ],
                "DEVICE_SIGNATURE_REQUIRED",
            )
            fresh = SignedClient(f)
            token = upgrade(fresh, account)
            security = fresh.api("/auth/security", token)
            self.assertGreater(security["withdrawalCooldownUntil"], int(time.time()))
            denied = fresh.api(
                "/withdrawals/" + first["id"] + "/confirm", token, old_code, want=422
            )
            self.assertTrue(denied["error"])
            self.assertEqual(fresh.api("/auth/session", token)["owner"], old.uid)
            with closing(sqlite3.connect(f.db)) as db:
                self.assertEqual(
                    db.execute("SELECT wid FROM withdrawal_email_receipts").fetchall(),
                    [(second["id"],)],
                )
            f.cli("audit-withdrawals")
            f.cli("audit-wallets")

    def test_concurrent_release_workers_share_the_first_promotion(self):
        with Instance(legacy_lan=True) as f, ExitStack() as stack:
            f.stop()
            f.legacy_lan = False
            peers = []
            with ExitStack() as ports:
                for _ in range(3):
                    reservation = ports.enter_context(socket.socket())
                    reservation.bind(("127.0.0.1", 0))
                    addr = "127.0.0.1:" + str(reservation.getsockname()[1])
                    peer = copy(f)
                    peer.base = "http://" + addr
                    peer.env = {**f.env, "EXCHANGE_BIND": addr}
                    peers.append(peer)

            def start(peer):
                peer.start()
                return peer

            with ThreadPoolExecutor(len(peers)) as pool:
                futures = [pool.submit(start, peer) for peer in peers]
                for job in futures:
                    peer = job.result()
                    stack.callback(peer.stop)
                    self.assertTrue(peer.api("/health")["deviceSignatureRequired"])
            self.assertEqual(marker(f), 0x6df8f0b1)

    def test_paid_escrow_credentials_staff_and_existing_signed_session_across_promotion(
        self,
    ):
        with Instance(legacy_lan=True) as f:
            case = test_c2c.MerchantFlows()
            case.f = f
            admin = f.staff["平台管理员"]
            case.admin = f.api("/login", data=admin)["token"]
            merchant, owner, account = case.user("device-policy-merchant")
            case.credit(merchant, 160)
            f.cmd(merchant, "merchant_apply")
            f.cmd(
                case.admin,
                "merchant_review",
                target=owner,
                decision="approved",
                required="50",
                reason="联调授信",
            )
            f.cmd(merchant, "merchant_pledge", quantity="50")
            buyer, buyer_id, _ = case.user("device-policy-buyer")
            ad = case.post(merchant, "60", "40")["id"]
            order = f.cmd(buyer, "p2p_order", ad=ad, quantity="12")["id"]
            f.cmd(buyer, "p2p_step", id=order, step="paid")
            op = uuid.uuid4().hex
            release = dict(
                kind="p2p_step",
                id=order,
                step="release",
                verification=f.release_proof(merchant, order, op),
            )
            resend = f.api("/c2c/releases/challenge", merchant, {"order": order}, op)[
                "resendAt"
            ]
            signed = SignedClient(f)
            credentials = dict(
                email=uuid.uuid4().hex + "@signed.test", password=uuid.uuid4().hex
            )
            good = signed.api(
                "/register",
                data={**credentials, **signed.email("register", credentials)},
            )["token"]
            signed_owner = signed.api("/auth/session", good)["owner"]
            legacy = copy(f)
            before = balances(f)
            f.stop()
            f.legacy_lan = False
            f.start()
            self.assertEqual(marker(f), 0x6df8f0b1)
            self.assertEqual(before, balances(f))
            self.assertTrue(f.api("/health")["deviceSignatureRequired"])
            self.assertNotIn("testLoginScope", f.api("/health"))
            self.assertEqual(signed.api("/auth/session", good)["owner"], signed_owner)
            denied = [
                legacy.api("/command", merchant, release, op, want=403),
                legacy.api(
                    "/c2c/releases/challenge", merchant, {"order": order}, op, want=403
                ),
                legacy.api(
                    "/withdrawals/challenge",
                    merchant,
                    {"asset": "USDT"},
                    uuid.uuid4().hex,
                    want=403,
                ),
                legacy.api("/staff/users", case.admin, want=403),
                legacy.api("/auth/device-key", data={}, want=403),
                legacy.api("/login", data=account, want=403),
            ]
            self.assertTrue(
                all(reply["code"] == "DEVICE_SIGNATURE_REQUIRED" for reply in denied)
            )
            self.assertEqual(legacy.api("/health")["mode"], "platform")
            self.assertEqual(before, balances(f))
            staff = SignedClient(f)
            new_admin = upgrade(staff, admin)
            self.assertEqual(staff.api("/auth/session", new_admin)["role"], "admin")
            shop = SignedClient(f)
            current = upgrade(shop, account)
            self.assertEqual(shop.api("/auth/session", current)["owner"], owner)
            shop.api("/command", current, release, op, want=422)
            # The seller submits a fresh email approval bound to the new session.
            time.sleep(max(0, resend - time.time() + 0.2))
            challenge = shop.api(
                "/c2c/releases/challenge", current, {"order": order}, op
            )
            letter = (
                f.path / "mailbox" / (challenge["challenge"] + ".eml")
            ).read_text()
            release["verification"] = {
                "challenge": challenge["challenge"],
                "code": re.search(r"验证码 (\d{8})", letter).group(1),
            }
            first = shop.api("/command", current, release, op)
            with second_service(f) as peer:
                replay = shop.send(
                    shop.envelope("/command", current, release, op), service=peer
                )
                self.assertEqual(first, replay)
            with closing(sqlite3.connect(f.db)) as db:
                self.assertEqual(
                    db.execute(
                        "SELECT free FROM wallets WHERE uid=? AND wallet='funding' AND asset='USDT'",
                        (buyer_id,),
                    ).fetchone(),
                    (12 * 10**8,),
                )
            f.stop()
            f.legacy_lan = True
            f.start()
            self.assertTrue(f.api("/health")["deviceSignatureRequired"])
            self.assertNotIn("testLoginScope", f.api("/health"))
            self.assertEqual(
                legacy.api("/auth/session", merchant, want=403)["code"],
                "DEVICE_SIGNATURE_REQUIRED",
            )
            self.assertEqual(shop.api("/auth/session", current)["owner"], owner)
            self.assertEqual(signed.api("/auth/session", good)["owner"], signed_owner)
            self.assertEqual(marker(f), 0x6df8f0b1)
            for audit in ("audit-wallets", "audit-c2c", "audit-device-activity"):
                f.cli(audit)

    def test_active_legacy_worker_and_busy_port_cannot_promote_ledger(self):
        with Instance(legacy_lan=True) as f:
            with socket.socket() as reserve:
                reserve.bind(("127.0.0.1", 0))
                addr = "127.0.0.1:" + str(reserve.getsockname()[1])
                env = {**f.env, "EXCHANGE_BIND": addr}
                active = subprocess.run(
                    [BIN, "serve"], env=env, capture_output=True, text=True, timeout=10
                )
                self.assertNotEqual(active.returncode, 0)
                self.assertIn("独占账本", active.stderr)
                self.assertEqual(marker(f), 0x28a0a080)
                self.assertFalse(f.api("/health")["deviceSignatureRequired"])
                f.stop()
                try:
                    reserve.listen()
                    busy = subprocess.run(
                        [BIN, "serve"],
                        env=env,
                        capture_output=True,
                        text=True,
                        timeout=10,
                    )
                    self.assertNotEqual(busy.returncode, 0)
                    self.assertIn("监听地址不可用", busy.stderr)
                    self.assertEqual(marker(f), 0x28a0a080)
                finally:
                    f.start()
