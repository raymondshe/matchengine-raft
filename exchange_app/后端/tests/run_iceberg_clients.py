"""Real signed H5, staff, support and exchange interactions, isolated balances."""

import argparse
import json
import os
import sqlite3
import subprocess
from contextlib import closing
from pathlib import Path

HERE = Path(__file__).resolve().parent
os.environ.setdefault(
    "EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server")
)
from test_iceberg import Icebergs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--direct", action="store_true")
    opts = parser.parse_args()
    case = Icebergs()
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
        f.cmd(case.b, "set_xlan_mode", expected="0", mode="earn")
        case.order(case.s, "sell", ".125", 1990)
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
            "flow": "iceberg",
            "drop": not opts.direct,
            "base": f.base,
            "key": str(key),
            "cert": str(cert),
            "mailbox": str(f.path / "mailbox"),
            "customer": case.bc,
            "uid": case.bid,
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
            assert db.execute(
                "SELECT wallet,state,quantity,remaining,reserve FROM orders WHERE iceberg_qty>0 ORDER BY seq"
            ).fetchall() == [
                ("spot", "cancelled", 23500000, 11000000, 0),
                ("margin:ETH", "cancelled", 9600000, 9600000, 0),
            ]
            assert db.execute(
                "SELECT COUNT(*) FROM support_cases WHERE kind='order'"
            ).fetchone() == (1,)
            assert db.execute("SELECT COUNT(*) FROM iceberg_receipts").fetchone() == (
                2,
            )
            assert db.execute("SELECT quantity FROM fills ORDER BY seq").fetchall() == [
                (5000000,),
                (5000000,),
                (2500000,),
            ]
            assert (
                db.execute(
                    "SELECT sum(delta) FROM xlan_settlements WHERE uid=?", (case.bid,)
                ).fetchone()[0]
                > 0
            )
        case.check(2, 2)
        for name in ("audit-support", "audit-trade-fees", "audit-self-trades"):
            f.cli(name)
        print(
            "Two signed icebergs, three fills, XLAN credits, two cancellations, support, trading fees and order book verified"
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    main()
