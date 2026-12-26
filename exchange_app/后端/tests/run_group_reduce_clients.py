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
from test_group_reduce import GroupReduce


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--direct", action="store_true")
    opts = parser.parse_args()
    case = GroupReduce()
    try:
        case.setUp()
        f = case.f
        case.a, case.uid, credentials = case.user("reduce-preview")
        case.credit(case.a, 2000)
        case.move(case.a, "futures", 2000)
        first = case.start()
        second = case.start("2.2")
        case.order_at(case.a, "sell", 1)
        case.order_at(case.b, "buy", 1)
        lock = case.order_at(case.a, "sell", ".2", 104, intent="close", contract=first)
        case.publish(0, 1000, "perp", "SOL")
        f.cmd(case.a, "set_xlan_mode", expected="0", mode="earn")
        case.order_at(case.m, "buy", ".3", 101)
        case.order_at(case.m, "buy", 3)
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
            "flow": "group_reduce",
            "drop": not opts.direct,
            "base": f.base,
            "key": str(key),
            "cert": str(cert),
            "mailbox": str(f.path / "mailbox"),
            "customer": credentials,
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

            def read(sql, *args):
                return db.execute(sql, args).fetchall()

            assert read("SELECT direction,quantity FROM position_reductions") == [
                ("long", 150000000)
            ]
            assert read(
                "SELECT contract FROM position_reduce_orders ORDER BY ordinal"
            ) == [(first,), (second,)]
            assert read("SELECT state,remaining FROM orders WHERE id=?", lock) == [
                ("open", 20000000)
            ]
            assert read(
                "SELECT count(*) FROM support_cases WHERE kind='position_reduce'"
            ) == [(1,)]
            assert (
                read("SELECT sum(delta) FROM xlan_settlements WHERE uid=?", case.uid)[
                    0
                ][0]
                > 0
            )
        for name in (
            "audit-support",
            "audit-perp-closes",
            "audit-trade-fees",
            "audit-wallets",
            "audit-order-limits",
            "audit-self-trades",
        ):
            f.cli(name)
        print(
            "One customer command, two child orders, three fills, reserved quantity, wallet, XLAN and support verified"
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    main()
