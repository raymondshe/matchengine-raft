"""Signed calculator to a real opening and close on the isolated test ledger."""

import json
import os
import sqlite3
import subprocess
import time
from contextlib import ExitStack, closing
from pathlib import Path

HERE = Path(__file__).resolve().parent
os.environ.setdefault(
    "EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server")
)
from run_insurance_settlements import FundedExchange


def main():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f = lab.f
        _, uid, account = lab.trader("estimate", 200)
        peer, _, _ = lab.trader("estimate-short", 200)
        maker, _, _ = lab.trader("estimate-maker", 200)
        policy = f.cmd(
            lab.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=200,
            takerPpm=500,
            expected="0",
        )
        lab.order(peer, "sell", 1, 100)
        lab.order(maker, "buy", 1, 98)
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
            flow="calculator",
            flag=str(f.path / "fee-refresh"),
            base=f.base,
            key=str(key),
            cert=str(cert),
            mailbox=str(f.path / "mailbox"),
            customer=account,
        )
        with subprocess.Popen(
            ["node", HERE / "browser_device_flow.cjs"], stdin=subprocess.PIPE
        ) as driver:
            try:
                driver.stdin.write(json.dumps(payload).encode())
                driver.stdin.close()
                wait = Path(payload["flag"])
                deadline = time.monotonic() + 100
                while (
                    driver.poll() is None
                    and not wait.exists()
                    and time.monotonic() < deadline
                ):
                    time.sleep(0.05)
                assert wait.exists(), "browser stopped before live schedule change"
                f.cmd(
                    lab.admin,
                    "set_trade_fees",
                    venue="perp",
                    symbol="SOL",
                    makerPpm=300,
                    takerPpm=500,
                    expected=policy["revision"],
                )
                wait.with_suffix(".ready").touch()
                assert driver.wait(timeout=90) == 0
            finally:
                if driver.poll() is None:
                    driver.terminate()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT intent,side,price,quantity,lev,state FROM orders WHERE uid=? ORDER BY rowid",
                (uid,),
            ).fetchall() == [
                ("open", "buy", 10000000000, 100000000, 10, "filled"),
                ("close", "sell", 9800000000, 100000000, 10, "filled"),
            ]
            assert db.execute(
                "SELECT free,held FROM wallets WHERE uid=? AND wallet='futures' AND asset='USDT'",
                (uid,),
            ).fetchone() == (19790100000, 0)
            assert db.execute("SELECT count(*) FROM fills").fetchone() == (2,)
        for name in ["audit-wallets", "audit-perp-closes", "audit-trade-fees"]:
            f.cli(name)
        print(
            "Two explicit orders only. The isolated wallet received the exact modeled 197.901 USDT ending balance."
        )


if __name__ == "__main__":
    main()
