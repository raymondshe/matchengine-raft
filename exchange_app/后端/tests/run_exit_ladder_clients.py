"""Private-chain deposits, tiered exit triggers, a live support case and admin audit."""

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
        owner, uid, account = lab.trader("tier")
        peer, _, _ = lab.trader("tier-counter")
        maker, _, _ = lab.trader("tier-liquidity")
        lab.order(owner, "buy", 3, 100)
        lab.order(peer, "sell", 3, 100)
        lot = f.api("/positions/risk?symbol=SOLUSDT", owner)["selected"]["id"]
        lab.order(maker, "buy", 1, 103)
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
            flow="exit-ladder",
            lot=lot,
            flag=str(f.path / "touch"),
            direct=bool(os.getenv("EXCHANGE_LADDER_DIRECT")),
            base=f.base,
            key=str(key),
            cert=str(cert),
            mailbox=str(f.path / "mailbox"),
            customer=account,
            uid=uid,
            admin=f.staff["平台管理员"],
            support=f.staff["客服坐席"],
        )

        with subprocess.Popen(
            ["node", HERE / "browser_device_flow.cjs"], stdin=subprocess.PIPE
        ) as proc:
            try:
                proc.stdin.write(json.dumps(payload).encode())
                proc.stdin.close()
                wait = f.path / "touch"
                end = time.monotonic() + 160
                while (
                    not wait.exists() and proc.poll() is None and time.monotonic() < end
                ):
                    time.sleep(0.15)
                assert wait.is_file(), "Browser did not reach first level"
                lab.mark(103)
                lab.order(maker, "buy", 1, 94)
                lab.mark(94)
                (f.path / "touch.done").touch()
                assert proc.wait(timeout=120) == 0
            finally:
                if proc.poll() is None:
                    proc.terminate()
        with closing(sqlite3.connect(f.db)) as db:
            result = db.execute(
                """SELECT tier,p.state,leg,o.quantity-o.remaining-o.stp_prevented FROM exit_plans p
            LEFT JOIN orders o ON p.order_id=o.id WHERE p.uid=? AND p.contract_id=? AND p.state<>'replaced' ORDER BY tier""",
                (uid, lot),
            ).fetchall()
            assert db.execute(
                "SELECT count(*) FROM exit_plans WHERE state='replaced' AND uid=?",
                (uid,),
            ).fetchone() == (5 if payload["direct"] else 0,)
            assert result == [
                (1, "triggered", "takeProfit", 100000000),
                (2, "triggered", "stopLoss", 100000000),
                (3, "cancelled", None, None),
            ], result
            assert db.execute(
                "SELECT quantity,state FROM contracts WHERE id=?", (lot,)
            ).fetchone() == (100000000, "open")
            assert db.execute(
                "SELECT count(*) FROM support_cases WHERE kind='exit_ladder'"
            ).fetchone() == (1,)
            assert db.execute("SELECT count(*) FROM fills").fetchone() == (3,)
            assert db.execute(
                "SELECT SUM(free+held) FROM wallets WHERE asset='USDT'"
            ).fetchone() == (900000000000,)
        for name in [
            "audit-exit-coverage",
            "audit-support",
            "audit-wallets",
            "audit-perp-closes",
            "audit-trade-fees",
            "audit-order-limits",
        ]:
            f.cli(name)
        print(
            "Three private-chain deposits, real 1 SOL profit and stop closes, one remaining SOL and six audits passed"
        )


if __name__ == "__main__":
    main()
