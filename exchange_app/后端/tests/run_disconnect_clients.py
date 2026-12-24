"""Exercise the app-wide foreground heartbeat, response loss, timeout and signed staff views."""

import json
import os
import subprocess
from contextlib import ExitStack
from pathlib import Path

HERE = Path(__file__).resolve().parent
os.environ.setdefault(
    "EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server")
)
from run_insurance_settlements import FundedExchange


def main():
    with ExitStack() as stack:
        ex = FundedExchange(stack)
        f, case = ex.f, ex.case
        customer, uid, creds = case.user("disconnect-client")
        ex.deposit(customer, 1500)
        case.move(customer, "spot", 600)
        case.move(customer, "margin:ETH", 400)
        case.move(customer, "futures", 500)
        spot = case.order(customer, "buy", ".1", 1900)["id"]
        case.order(customer, "buy", ".05", 1850, wallet="margin")
        case.order(customer, "sell", "1", "105", sym="SOL", venue="perp", leverage=5)
        key, cert = f.path / "web.key", f.path / "web.crt"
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
        q = dict(
            flow="disconnect",
            base=f.base,
            key=str(key),
            cert=str(cert),
            mailbox=str(f.path / "mailbox"),
            customer=creds,
            uid=uid,
            order=spot,
            admin=f.staff["平台管理员"],
            support=f.staff["客服坐席"],
        )
        subprocess.run(
            ["node", HERE / "browser_device_flow.cjs"],
            input=json.dumps(q).encode(),
            timeout=150,
            check=True,
        )
        for name in [
            "audit-cancel-orders",
            "audit-wallets",
            "audit-support",
            "audit-trade-fees",
        ]:
            f.cli(name)
        case.tearDown()
        print("Disconnect guard Anvil settlement and support records verified.")


if __name__ == "__main__":
    main()
