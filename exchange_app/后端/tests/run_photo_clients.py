"""Private customer, agent and administrator sessions for chat media."""

import hashlib
import json
import os
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
os.environ.setdefault(
    "EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server")
)


from fixture import Instance
from test_support_photos import Photos


def main():
    case = Photos()
    try:
        case.setUp()
        f = case.f
        artifacts = HERE.parents[1] / "前端/artifacts"
        mobile = artifacts / "邀请-划转.png"
        reply = artifacts / "邀请-好友返费.png"
        assert mobile.is_file() and reply.is_file()
        key, cert = f.path / "tls.key", f.path / "tls.crt"
        subprocess.run(
            [
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-sha256",
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=DNS:localhost,IP:127.0.0.1",
                "-keyout",
                key,
                "-out",
                cert,
            ],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )

        lan = Instance(legacy_lan=True).__enter__()
        case.addCleanup(lan.__exit__, None, None, None)
        device = Photos()
        device.f = lan
        device.a, device.uid, device.creds = device.user("lan-support")
        device.t = device.room()
        payload = {
            "lan": lan.base,
            "lanMailbox": str(lan.path / "mailbox"),
            "lanCustomer": device.creds,
            "lanSupport": lan.staff["客服坐席"],
            "lanTicket": device.t,
            "flow": "photos",
            "base": f.base,
            "key": str(key),
            "cert": str(cert),
            "mailbox": str(f.path / "mailbox"),
            "customer": case.creds,
            "ticket": case.t,
            "mobile": str(mobile),
            "answer": str(reply),
            "admin": f.staff["平台管理员"],
            "support": f.staff["客服坐席"],
        }
        subprocess.run(
            ["node", HERE / "browser_device_flow.cjs"],
            input=json.dumps(payload).encode(),
            timeout=230,
            check=True,
        )
        assert case.sql("SELECT count(*) FROM support_photo_ops") == [(2,)]
        assert case.sql("SELECT count(DISTINCT sender) FROM support_photos") == [(2,)]
        original = {hashlib.sha256(x.read_bytes()).hexdigest() for x in (mobile, reply)}
        assert all(
            row[0] not in original
            for row in case.sql("SELECT original_hash FROM support_photos")
        )
        assert original == {
            row[0] for row in device.sql("SELECT original_hash FROM support_photos")
        }
        case.verify(2)
        device.verify(2)
        print(
            "Two original uploads and exactly two private support receipts. Wallet and support checks passed."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    main()
