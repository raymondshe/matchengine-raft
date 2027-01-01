"""Real signed H5, staff, support and exchange interactions, isolated balances."""

import argparse
import csv
import json
import os
import sqlite3
import subprocess
import time
from contextlib import closing
from decimal import Decimal
from pathlib import Path

HERE = Path(__file__).resolve().parent
os.environ.setdefault(
    "EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server")
)
from test_portfolio import Portfolio


def dated_wallet(case):
    # Replay real transfers in the disposable fixture. Only the test clock
    # changes, so the final balances and fee/position expectations stay exact.
    f = case.f
    # The daily CSV uses UTC. At 00:00–07:59 Beijing time, yesterday's
    # Beijing noon is still *today* in UTC. End the history before both
    # day boundaries so only the three live movements appear in that CSV.
    noon = int(time.time()) // 86400 * 86400 + 12 * 3600
    amounts = [
        24,
        18,
        -12,
        34,
        -5,
        -50,
        7,
        23,
        48,
        -36,
        -29,
        57,
        -12,
        -7,
        17,
        -25,
        11,
        -20,
        40,
        -30,
        13,
    ]
    amounts.append(-sum(amounts))
    with closing(sqlite3.connect(f.db)) as db:
        with db:
            db.execute(
                "UPDATE movements SET created=? WHERE uid=?",
                (noon - 35 * 86400, case.uid),
            )
        for i, x in enumerate(amounts):
            prev = db.execute(
                "SELECT max(seq) FROM movements WHERE uid=?", (case.uid,)
            ).fetchone()[0]
            src, dst = ("spot", "futures") if x > 0 else ("futures", "spot")
            case.move(case.a, dst, abs(x), source=src)
            with db:
                count = db.execute(
                    "UPDATE movements SET created=? WHERE uid=? AND seq>?",
                    (noon - (len(amounts) - i) * 86400, case.uid, prev),
                ).rowcount
                assert count == 2


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--customer-only", action="store_true")
    opts = parser.parse_args()
    case = Portfolio()
    try:
        case.setUp()
        f = case.f
        dated_wallet(case)
        key_order = case.populate()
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
        downloads = f.path / "statements"
        downloads.mkdir()
        payload = {
            "statementDir": str(downloads),
            "flow": "portfolio",
            "order": key_order,
            "customerOnly": opts.customer_only,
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
        files = list(downloads.glob("exchange-ledger-*.csv"))
        assert len(files) == 2
        lengths = []
        for path in files:
            with path.open(encoding="utf-8-sig", newline="") as file:
                rows = list(csv.DictReader(file))
            assert all(
                r["账户UID"] == case.uid
                and r["资产"] == "USDT"
                and r["钱包"] == "合约账户"
                and "时间(UTC)" in r
                for r in rows
            )
            lengths.append(len(rows))
            assert (rows[-1]["变动后可用"], rows[-1]["变动后冻结"]) == ("188.3", "59.2")
            cash = sum(Decimal(r["可用变动"]) + Decimal(r["冻结变动"]) for r in rows)
            assert cash == (Decimal("-2.5") if len(rows) == 3 else Decimal("247.5"))
        assert sorted(lengths) == [3, 26], lengths
        print(
            "Daily and range exports reconciled. 3 and 26 rows, UTC, 188.3 free + 59.2 held."
        )
        with closing(sqlite3.connect(f.db)) as db:
            if not opts.customer_only:
                assert db.execute(
                    "SELECT COUNT(*) FROM support_cases WHERE kind='reserve'"
                ).fetchone() == (1,)
            assert db.execute(
                "SELECT reserve FROM orders WHERE id=?", (key_order,)
            ).fetchone() == (7600000000,)
            assert db.execute(
                "SELECT free FROM wallets WHERE uid=? AND wallet='futures' AND asset='USDT'",
                (case.uid,),
            ).fetchone() == (18830000000,)
        for name in [
            "audit-wallets",
            "audit-support",
            "audit-order-limits",
            "audit-isolated-margin",
        ]:
            f.cli(name)
    finally:
        case.doCleanups()


if __name__ == "__main__":
    main()
