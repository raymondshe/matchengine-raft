"""Check the signed funding cover lifecycle on a private EVM and ledger."""

import json
import os
import sqlite3
import subprocess
from contextlib import ExitStack, closing
from pathlib import Path

HERE = Path(__file__).resolve().parent
os.environ.setdefault(
    "EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server")
)
from run_insurance_settlements import FundedExchange
from test_funding_cover import seed_elapsed, settle_fixture


def run(payload):
    subprocess.run(
        ["node", HERE / "browser_device_flow.cjs"],
        input=json.dumps(payload).encode(),
        timeout=190,
        check=True,
    )


def main():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f = lab.f
        customer, uid, account = lab.trader("single-cover", 200)
        peer, _, _ = lab.trader("cover-peer", 200)
        lab.case.move(customer, "funding", 190, source="futures")
        lab.order(customer, "buy", 1, 100)
        lab.order(peer, "sell", 1, 100)
        maker_bid, _, _ = lab.trader("depth-bid", 300)
        maker_ask, _, _ = lab.trader("depth-ask", 300)
        lab.order(maker_bid, "buy", 21, "99.99")
        lab.order(maker_ask, "sell", 21, "100.01")
        seed_elapsed(f, "SOL", 100)
        lab.case.wait_for(
            lambda: (
                f.api("/funding/cover?symbol=SOL", customer).get("estimate")
                == {"due": "0.01", "incoming": "0", "gap": "0.01"}
            )
        )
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
            flow="funding-cover",
            base=f.base,
            key=str(key),
            cert=str(cert),
            mailbox=str(f.path / "mailbox"),
            customer=account,
            uid=uid,
            admin=f.staff["平台管理员"],
            support=f.staff["客服坐席"],
        )
        run(payload)
        with closing(sqlite3.connect(f.db)) as db:
            [(ref, end, source, cap, keep)] = db.execute(
                "SELECT id,ends_ms,source,cap,keep_free FROM funding_covers WHERE uid=?",
                (uid,),
            ).fetchall()
            assert (source, cap, keep) == ("funding", 10**8, 100 * 10**8)
            assert db.execute(
                "SELECT COUNT(*) FROM funding_cover_results"
            ).fetchone() == (0,)
            assert db.execute(
                "SELECT COUNT(*) FROM movements WHERE ref=?", (ref,)
            ).fetchone() == (0,)
        settle_fixture(f, end, "SOL", 100)
        with closing(sqlite3.connect(f.db)) as db:
            [(state, amount, before, free, credit, debit)] = db.execute(
                "SELECT state,amount,source_before,futures_before,credit,debit FROM funding_cover_results WHERE cover=?",
                (ref,),
            ).fetchall()
            assert (state, amount, before, free) == ("covered", 10**6, 190 * 10**8, 0)
            assert credit == debit + 1
        run(
            dict(
                payload,
                base=f.base,
                after=True,
                reference=ref,
                credit=str(credit),
                debit=str(debit),
            )
        )
        for name in ["audit-wallets", "audit-support", "audit-funding"]:
            f.cli(name)


if __name__ == "__main__":
    main()
