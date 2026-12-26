"""Fund a pool on private Anvil, stake XLAN from a perpetual fill and verify three signed clients."""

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


def main():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f = lab.f
        a, uid, customer = lab.trader("pool-long", 200)
        b, _, _ = lab.trader("pool-short", 200)
        lab.deposit(lab.admin, 100)
        f.cmd(
            lab.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )
        for t in [a, b]:
            f.cmd(t, "set_xlan_mode", mode="earn", expected="0")
        lab.order(a, "buy", 1, 100)
        lab.order(b, "sell", 1, 100)
        first = f.api("/fees/xlan", a)["items"][0]
        assert first["delta"] == "0.0025"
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
            flow="launchpool",
            direct=bool(os.getenv("EXCHANGE_POOL_DIRECT")),
            base=f.base,
            key=str(key),
            cert=str(cert),
            mailbox=str(f.path / "mailbox"),
            customer=customer,
            uid=uid,
            source=first["id"],
            admin=f.staff["平台管理员"],
            support=f.staff["客服坐席"],
        )
        subprocess.run(
            ["node", HERE / "browser_device_flow.cjs"],
            input=json.dumps(payload).encode(),
            timeout=205,
            check=True,
        )
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT done,paid,locked,returned FROM launch_pools"
            ).fetchall() == [(1, 1000000000, 0, 0)]
            actions = ["publish"]
            if payload["direct"] and os.getenv("EXCHANGE_POOL_NO_FACTOR"):
                actions.extend(["pause", "resume"])
            actions.extend(["stake", "redeem", "settle", "return"])
            assert db.execute(
                "SELECT action FROM launch_events ORDER BY seq"
            ).fetchall() == [(k,) for k in actions]
            assert db.execute(
                "SELECT COUNT(*) FROM support_cases WHERE kind='launchpool'"
            ).fetchone() == (1,)
            assert db.execute(
                "SELECT free,held FROM wallets WHERE uid=? AND asset='XLAN'", (uid,)
            ).fetchone() == (250000, 0)
            assert db.execute(
                "SELECT free FROM wallets WHERE uid=? AND wallet='spot' AND asset='USDT'",
                (uid,),
            ).fetchone() == (1000000000,)
            assert db.execute(
                "SELECT COUNT(*) FROM launch_events WHERE intent LIKE '%authenticatorCode%'"
            ).fetchone() == (0,)
        for cmd in [
            "audit-wallets",
            "audit-trade-fees",
            "audit-support",
            "audit-funding",
            "audit-perp-closes",
        ]:
            f.cli(cmd)
        print(
            f"Verified 0.0025 XLAN principal, exactly one 10 USDT credit, {len(actions)} events and private-chain reconciliation"
        )


if __name__ == "__main__":
    main()
