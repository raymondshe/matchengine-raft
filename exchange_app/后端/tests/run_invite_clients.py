"""Signed invitation links, two-sided settlement and scoped support on a disposable ledger."""

import json
import os
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
os.environ.setdefault(
    "EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server")
)

from test_invites import Invites, creds


def main():
    case = Invites()
    try:
        case.setUp()
        f = case.f
        case.book()
        order = case.buy()
        rec = case.view()["items"][0]
        newcomer = creds("newcomer")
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

        payload = {
            "flow": "invite",
            "base": f.base,
            "key": str(key),
            "cert": str(cert),
            "mailbox": str(f.path / "mailbox"),
            "customer": case.bc,
            "inviter": case.hc,
            "newcomer": newcomer,
            "uid": case.uid,
            "hid": case.hid,
            "rec": rec,
            "order": order,
            "admin": f.staff["平台管理员"],
            "support": f.staff["客服坐席"],
        }
        subprocess.run(
            ["node", HERE / "browser_device_flow.cjs"],
            input=json.dumps(payload).encode(),
            timeout=260,
            check=True,
        )
        assert case.sql("SELECT count(*) FROM invite_members") == [(2,)]
        assert case.sql("SELECT count(*) FROM invite_links") == [(2,)]
        assert case.sql("SELECT count(*) FROM invite_retired") == [(1,)]
        assert case.sql("SELECT active FROM invite_programs ORDER BY seq") == [
            (1,),
            (0,),
            (1,),
        ]
        assert case.sql("SELECT count(*) FROM support_cases WHERE kind='invite'") == [
            (1,)
        ]
        proof = f.email_proof("device", newcomer)
        case.b = f.api("/login", data={**newcomer, **proof})["token"]
        case.credit(case.b, 300)
        case.move(case.b, "spot", 250)
        case.buy(".1")
        awarded = case.view()["items"][0]
        assert (awarded["pct"], awarded["amount"]) == (4, "0.000004")
        for name in (
            "audit-wallets",
            "audit-support",
            "audit-spot-settlements",
            "audit-trade-fees",
        ):
            f.cli(name)
        print(
            "The browser registration retained its original terms on a new device after retirement and pause/resume."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    main()
