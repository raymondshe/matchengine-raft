"""Batch transfers, lost receipt, journal, support redaction and management audit on a sandbox."""

import json
import subprocess
from pathlib import Path

from test_transfer_batches import Batches

HERE = Path(__file__).resolve().parent


def browser(f, account):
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
        "flow": "transfer-batch",
        "support": f.staff["客服坐席"],
        "admin": f.staff["平台管理员"],
        "base": f.base,
        "key": str(key),
        "cert": str(cert),
        "mailbox": str(f.path / "mailbox"),
        "customer": account,
    }
    subprocess.run(
        ["node", HERE / "browser_device_flow.cjs"],
        input=json.dumps(payload).encode(),
        timeout=150,
        check=True,
    )


if __name__ == "__main__":
    case = Batches()
    try:
        case.setUp()
        browser(case.f, case.credentials)
        # The browser has replaced both staff devices. Verify from the offline ledger, not their old sessions.
        case.f.api("/staff/ledger/audit", case.admin, want=401)
        case.f.stop()
        case.f.cli("audit-wallets")
        case.f.cli("audit-support")
    finally:
        case.doCleanups()
