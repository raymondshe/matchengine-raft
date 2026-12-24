"""Signed three-role UI tests on a private ledger with disposable contracts."""

import json
import os
import subprocess
import threading
from pathlib import Path

HERE = Path(__file__).resolve().parent
os.environ.setdefault(
    "EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server")
)
from test_pnl_targets import Targets


def main():
    case = Targets()
    try:
        case.setUp()
        f = case.f
        case.lot("buy", "SOL", "1", 100)
        case.lot("sell", "ETH", ".2", 2000)
        case.limit(case.owner, "ETH", "buy", ".02", 1900)
        case.limit(case.maker, "SOL", "buy", ".65", "99.5")
        case.limit(case.maker, "ETH", "sell", ".2", 2050)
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
        signal = f.path / "advance-quote"
        done = threading.Event()

        def trigger():
            while not done.wait(0.07):
                if signal.exists():
                    f.perp_prices["SOL"] = 104
                    f.index_prices["SOL"] = 104
                    return

        worker = threading.Thread(target=trigger, daemon=True)
        worker.start()
        payload = {
            "flow": "target",
            "advance": str(signal),
            "base": f.base,
            "key": str(key),
            "cert": str(cert),
            "mailbox": str(f.path / "mailbox"),
            "customer": case.creds,
            "uid": case.uid,
            "admin": f.staff["平台管理员"],
            "support": f.staff["客服坐席"],
        }
        subprocess.run(
            ["node", HERE / "browser_device_flow.cjs"],
            input=json.dumps(payload).encode(),
            timeout=240,
            check=True,
        )
        done.set()
        worker.join(timeout=1)
        assert case.sql("SELECT state FROM pnl_targets ORDER BY seq") == [
            ("cancelled",),
            ("replaced",),
            ("profit",),
        ]
        assert case.sql(
            "SELECT count(*) FROM support_cases WHERE kind='pnl_target'"
        ) == [(1,)]
        assert case.sql(
            "SELECT count(*) FROM close_batches WHERE state='done' AND released=760000000"
        ) == [(1,)]
        for name in (
            "audit-wallets",
            "audit-close-all",
            "audit-support",
            "audit-trade-fees",
        ):
            f.cli(name)
    finally:
        if "done" in locals():
            done.set()
        case.doCleanups()


if __name__ == "__main__":
    main()
