"""Signed real UI and a simulated settlement hour on a disposable offer."""

import json
import os
import sqlite3
import subprocess
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path
from threading import Event

HERE = Path(__file__).resolve().parent
os.environ.setdefault(
    "EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server")
)
from fixture import Instance
from test_reinvest import shift_offer


def main():
    with Instance(sandbox=True) as f:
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
        payload = dict(
            roll=True,
            flags=str(f.path),
            flow="earn",
            base=f.base,
            key=str(key),
            cert=str(cert),
            mailbox=str(f.path / "mailbox"),
            admin=f.staff["平台管理员"],
            support=f.staff["客服坐席"],
        )
        stop = Event()

        def settle():
            for _ in range(1300):
                if stop.wait(0.1):
                    return
                if (f.path / "roll-time").is_file():
                    with closing(sqlite3.connect(f.db)) as db:
                        product = db.execute("SELECT id FROM earn_products").fetchone()[
                            0
                        ]
                    shift_offer(f, product)
                    for _ in range(150):
                        if stop.wait(0.1):
                            return
                        with closing(sqlite3.connect(f.db)) as db:
                            if db.execute(
                                "SELECT COUNT(*) FROM earn_events WHERE op='reward'"
                            ).fetchone() == (1,):
                                (f.path / "roll-ready").touch()
                                return
                    raise AssertionError("automatic settlement missed")
            raise AssertionError("browser did not request settlement")

        with ThreadPoolExecutor(1) as pool:
            task = pool.submit(settle)
            try:
                subprocess.run(
                    ["node", HERE / "browser_device_flow.cjs"],
                    input=json.dumps(payload).encode(),
                    timeout=175,
                    check=True,
                )
            finally:
                stop.set()
                task.result(timeout=10)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*) FROM support_cases WHERE kind='earn'"
            ).fetchone() == (1,)
            assert db.execute("SELECT count(*) FROM earn_roll_rules").fetchone() == (3,)
            assert db.execute("SELECT count(*) FROM earn_roll_postings").fetchone() == (
                2,
            )
            wallet = dict(
                db.execute(
                    "SELECT wallet,free FROM wallets JOIN users ON users.id=wallets.uid WHERE role='customer' AND uid<>'@reserve' AND asset='USDT'"
                )
            )
            principal, paid = db.execute(
                "SELECT principal,paid FROM earn_products"
            ).fetchone()
            assert principal == wallet["earn"] == 52512345678 + 100000 + 1
            assert (
                wallet["spot"] == paid - 100001 and wallet["funding"] == 47487654322
            ), wallet
        f.cli("audit-wallets")
        f.cli("audit-support")
        print(
            "Both reinvestments, retained reward, UID scoped support card and ledger audited."
        )


if __name__ == "__main__":
    main()
