"""Real signed H5, staff, support and exchange interactions, isolated balances."""

import argparse
import json
import os
import sqlite3
import subprocess
from contextlib import closing
from pathlib import Path

HERE = Path(__file__).resolve().parent
os.environ.setdefault("EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server"))
from test_scaled import Scaled


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--direct", action="store_true")
    opts = parser.parse_args()
    case = Scaled()
    try:
        case.setUp()
        f = case.f
        f.cmd(
            case.admin,
            "set_trade_fees",
            venue="spot",
            symbol="ETH",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )
        f.cmd(case.a, "set_xlan_mode", expected="0", mode="earn")
        f.cmd(case.admin, "sandbox_trade_assets")
        f.cmd(case.admin, "fund_pool", asset="ETH", quantity="0.05")
        case.move(case.a, "margin:ETH", 120)
        case.order(case.b, "sell", ".012", 1890)
        case.order(case.b, "sell", 1, 100, sym="SOL", venue="perp", leverage=5)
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
            "flow": "scaled",
            "drop": not opts.direct,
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
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT wallet,state,parts FROM scaled_summary ORDER BY seq").fetchall() == [
                ("spot", "partial", 3),
                ("margin:ETH", "closed", 3),
                ("futures", "partial", 3),
                ("futures", "closed", 2),
            ]
            assert db.execute("SELECT COUNT(*) FROM support_cases WHERE kind='scaled'").fetchone() == (1,)
            assert db.execute("SELECT COUNT(*) FROM scaled_legs").fetchone() == (11,)
            assert db.execute(
                "SELECT COUNT(*) FROM orders WHERE uid=? AND state='open'", (case.uid,)
            ).fetchone() == (0,)
            assert db.execute(
                "SELECT SUM(amount) FROM margin_loan_events WHERE uid=? AND action='borrow'", (case.uid,)
            ).fetchone() == (3000000,)
            assert db.execute(
                "SELECT COALESCE(SUM(principal),0) FROM loans WHERE uid=?", (case.uid,)
            ).fetchone() == (0,)
        f.api("/staff/ledger/audit", case.admin, want=401)
        f.api("/orders/scaled", case.a, want=401)
        for check in [
            "audit-wallets",
            "audit-support",
            "audit-order-limits",
            "audit-trade-fees",
            "audit-isolated-margin",
            "audit-spot-settlements",
            "audit-perp-closes",
        ]:
            f.cli(check)
    finally:
        case.doCleanups()


if __name__ == "__main__":
    main()
