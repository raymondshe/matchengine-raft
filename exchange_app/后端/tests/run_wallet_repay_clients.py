"""On a private chain, leave a spot order open and keep collateral while paying two markets."""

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
from interest_time import shift_loan


def main():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f, case = lab.f, lab.case
        owner, uid, account = case.user("wallet-repay")
        maker, _, _ = case.user("margin-book")
        lab.deposit(owner, 1000)
        address = lab.deposit(maker, 500)
        txid = lab.node.send_asset("ETH", address, "1")
        lab.node.finalize()
        f.verify(maker, "ERC20", txid)
        lab.deposit(lab.admin, 500)
        f.cmd(lab.admin, "fund_pool", asset="USDT", quantity="500")
        case.move(owner, "margin:ETH", 200)
        f.cmd(owner, "borrow", symbol="ETH", asset="USDT", quantity="150")
        case.move(maker, "spot", 1, "ETH")
        case.move(maker, "spot", 500)
        case.order(maker, "sell", ".15", 2000)
        assert (
            case.order(owner, "buy", ".15", 2000, wallet="margin:ETH")["filled"]
            == "0.15"
        )
        case.move(owner, "margin:SOL", 100)
        f.cmd(owner, "borrow", symbol="SOL", asset="USDT", quantity="50")
        case.move(owner, "spot", 90)
        order = case.order(owner, "buy", ".01", 2000)["id"]
        assert case.wallet(owner, "spot") == 70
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
        only_interest = bool(os.getenv("EXCHANGE_REPAY_INTEREST"))
        if only_interest:
            shift_loan(f, uid, 3*86400 if os.getenv("EXCHANGE_DAILY_INTEREST") else 86400)
            with closing(sqlite3.connect(f.db)) as db, db:
                cash = db.execute(
                    "SELECT free FROM wallets WHERE uid=? AND wallet='funding' AND asset='USDT'",
                    (uid,),
                ).fetchone()[0]
        payload = dict(
            interest=only_interest,
            daily=bool(os.getenv("EXCHANGE_DAILY_INTEREST")),
            limits=bool(os.getenv("EXCHANGE_MARGIN_LIMITS")),
            flow="wallet-repay",
            direct=bool(os.getenv("EXCHANGE_REPAY_DIRECT")),
            base=f.base,
            key=str(key),
            cert=str(cert),
            mailbox=str(f.path / "mailbox"),
            customer=account,
            uid=uid,
            admin=f.staff["平台管理员"],
            support=f.staff["客服坐席"],
        )
        subprocess.run(
            ["node", HERE / "browser_device_flow.cjs"],
            input=json.dumps(payload).encode(),
            timeout=195,
            check=True,
        )
        with closing(sqlite3.connect(f.db)) as db:

            def row(sql, *args):
                return db.execute(sql, args).fetchone()

            if payload["limits"]:
                assert row("SELECT count(*) FROM margin_limits WHERE uid=?", uid) == (
                    2,
                )
                assert row("SELECT count(*) FROM margin_limit_checks") == (2,)
                assert row(
                    "SELECT count(*) FROM support_cases WHERE kind='margin_limit'"
                ) == (1,)
                assert row(
                    "SELECT principal FROM loans WHERE uid=? AND symbol='ETH' AND asset='USDT'",
                    uid,
                ) == (17800000000,)
                assert row("SELECT state FROM orders WHERE id=?", order) == ("open",)
                for check in [
                    "audit-wallets",
                    "audit-isolated-margin",
                    "audit-spot-settlements",
                    "audit-support",
                    "audit-trade-fees",
                ]:
                    f.cli(check)
                print(
                    "Signed borrowing limits, preserved book collateral and five ledger audits verified."
                )
                return
            assert row(
                "SELECT count(*) FROM margin_repay_batches WHERE uid=?", uid
            ) == (1,)
            if only_interest:
                assert row(
                    "SELECT count(*) FROM support_cases WHERE kind='margin_interest'"
                ) == (1,)
                assert row("SELECT count(*) FROM margin_repay_lines") == (1,)
                assert row(
                    "SELECT principal,interest FROM loans WHERE uid=? AND symbol='ETH'",
                    uid,
                ) == (15000000000, 0)
                paid, principal = row(
                    "SELECT interest_part,principal_part FROM margin_loan_events WHERE source='wallet_repay'"
                )
                assert paid > 0 and principal == 0
                assert row(
                    "SELECT free FROM wallets WHERE uid=? AND wallet='funding' AND asset='USDT'",
                    uid,
                ) == (cash - paid,)
                assert row("SELECT state FROM orders WHERE id=?", order) == ("open",)
                for name in (
                    "audit-wallets",
                    "audit-isolated-margin",
                    "audit-support",
                    "audit-trade-fees",
                    "audit-spot-settlements",
                ):
                    f.cli(name)
                print(
                    "Interest-only debit, open principal, retained order and five audits passed."
                )
                return
            assert row(
                "SELECT count(*) FROM support_cases WHERE kind='wallet_repay'"
            ) == (1,)
            assert row("SELECT count(*) FROM margin_repay_lines") == (2,)
            assert row(
                "SELECT principal,interest FROM loans WHERE uid=? AND symbol='ETH'", uid
            ) == (0, 0)
            assert row(
                "SELECT amount FROM margin_loan_events WHERE source='wallet_repay' AND symbol='SOL'"
            ) == (2000000000,)
            interest = row(
                "SELECT interest_part FROM margin_loan_events WHERE source='wallet_repay' AND symbol='ETH'"
            )[0]
            for w, asset, free, held in [
                ("margin:ETH", "ETH", 15000000, 0),
                ("margin:ETH", "USDT", 0, 0),
                ("margin:SOL", "USDT", 13000000000, 0),
                ("funding", "USDT", 58000000000 - interest, 0),
                ("spot", "USDT", 0, 2000000000),
            ]:
                assert row(
                    "SELECT free,held FROM wallets WHERE uid=? AND wallet=? AND asset=?",
                    uid,
                    w,
                    asset,
                ) == (free, held), (w, asset)
            assert row("SELECT state FROM orders WHERE id=?", order) == ("open",)
            assert row("SELECT count(*) FROM fills") == (1,)
        for cmd in [
            "audit-wallets",
            "audit-trade-fees",
            "audit-support",
            "audit-isolated-margin",
            "audit-spot-settlements",
        ]:
            f.cli(cmd)
        print(
            "Two debts, exact account draws, accrued interest, 0.15 ETH collateral, open order and five domain audits verified."
        )


if __name__ == "__main__":
    main()
