"""Private C2C purchase -> standing orders -> private portfolio receipts -> signed restoration -> local ETH payout."""

import argparse
import os
import sqlite3
import uuid
from contextlib import ExitStack, closing
from decimal import Decimal as D
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_evm_withdrawals import PayoutLab
    from run_ledger_recovery import handoff, keys
    from run_spot_order_lists import (
        buy_from_merchant,
        fund_from_chain,
        withdraw_remainder,
    )
    from test_balance_days import ROOT as DAYS
    from test_balance_days import ROWS
    from test_c2c_express import ExpressCase
    from test_email_security import new_device
    from test_portfolio import HOLDS
    from test_portfolio import ROOT as WALLET
    from test_scaled import ROOT, confirm, spec

    with ExitStack() as stack:
        with patch.object(fixture, "BIN", previous):
            case = ExpressCase()
            case.setUp()
            stack.callback(case.doCleanups)
            f = case.f
            lab = PayoutLab(f)
            stack.callback(lab.close)
            merchant, mid, _ = case.user("asset-shop")
            a, _, cred = case.user("asset-owner")
            b, _, _ = case.user("asset-maker")
            fund_from_chain(case, lab.eth, merchant, "USDT", 1000)
            fund_from_chain(case, lab.eth, b, "ETH", 1)
            buy_from_merchant(case, merchant, mid, a)
            case.move(a, "spot", 300)
            case.move(b, "spot", 1, "ETH")
            original = case.order(a, "buy", ".02", 2000)["id"]
            q = f.api(ROOT + "/preview", a, spec(lower="1500", upper="1700"))
            batch = f.api("/command", a, confirm(q), uuid.uuid4().hex)["id"]
            old = f.cmd(
                a,
                "ticket",
                receipt={"type": "scaled", "id": batch},
                body="核对三笔委托",
            )["id"]
            path = "/tickets/" + old + "/messages"
            proof = f.api(path, a)["caseReceipt"]["initial"]
            money = case.me(a)["wallets"]
            f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            assert (
                "'reserve'"
                not in db.execute(
                    "SELECT sql FROM sqlite_schema WHERE name='support_cases'"
                ).fetchone()[0]
            )
        f.start()
        assert (
            case.me(a)["wallets"] == money
            and f.api(path, a)["caseReceipt"]["initial"] == proof
        )
        url = HOLDS + "?wallet=spot&asset=USDT"
        now = f.api(WALLET, a)
        assert now["reconciled"] and now["total"]["net"] == "300"
        locks = f.api(url, a)
        assert locks["held"] == locks["explained"] == "88" and locks["count"] == 4
        ref = next(row["id"] for row in locks["items"] if row["reference"] == original)
        key = {"type": "reserve", "id": ref}
        ticket = f.cmd(a, "ticket", receipt=key, body="请核对旧版挂单冻结")["id"]
        link = "/tickets/" + ticket + "/messages"
        case.order(b, "sell", ".005", 2000)
        first = f.api(link, a)["caseReceipt"]
        assert first["initial"]["amount"] == "40" and first["current"]["amount"] == "30"
        assert f.api(url, a)["held"] == "78"
        days = DAYS + "?zone=UTC&asset=USDT&period=30d"
        daily = f.api(days, a)["items"][-1]
        assert daily["balance"] == {"free": "212", "held": "78", "total": "290"}
        today = (
            ROWS
            + "?zone=UTC&asset=USDT&day="
            + daily["day"]
            + "&snapshot="
            + daily["snapshot"]
        )
        original_rows = f.api(today, a)
        assert len(original_rows["items"]) > 1
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert first == f.api(link, a)["caseReceipt"]
        assert f.api(url, a)["explained"] == "78"
        assert f.api(path, a)["caseReceipt"]["initial"] == proof
        print(
            "Recovered legacy receipts, open locks, partial fill and signed reserve inquiry.",
            flush=True,
        )
        case.order(b, "sell", ".015", 2000)
        assert f.api(link, a)["caseReceipt"]["current"]["state"] == "released"
        assert f.cmd(a, "scaled_cancel", id=batch)["count"] == 3
        assert f.api(url, a)["held"] == "0"
        assert case.wallet(a, "spot") == 260 and case.wallet(a, "spot", "ETH") == D(
            ".02"
        )
        assert f.api(WALLET, a)["total"]["net"] == "300"
        withdraw_remainder(case, lab, a)
        assert f.api(WALLET, a)["total"]["net"] == "260"
        assert f.api(today, a) == original_rows
        assert f.api(days, a)["items"][-1]["balance"] == {
            "free": "260",
            "held": "0",
            "total": "260",
        }
        print(
            "Signed daily journal before handoff preserved after new fills. Current balance 260 USDT."
        )
        marker = f.device
        nxt = new_device()
        login = f.api(
            "/login", data={**cred, **f.email_proof("device", cred, nxt)}, device=nxt
        )
        f.api(WALLET, a, want=401)
        f.api(url, a, want=401)
        f.api(days, a, want=401)
        f.api(today, a, want=401)
        f.device = nxt
        a = login["token"]
        assert f.api(WALLET, a)["total"]["net"] == "260"
        assert f.api(link, a)["caseReceipt"]["initial"] == first["initial"]
        f.device = marker
        report = f.api("/staff/ledger/audit", case.admin)
        assert (report["reserveDifferences"], report["mismatches"]) == (0, 0)
        for cmd in [
            "audit-wallets",
            "audit-support",
            "audit-spot-settlements",
            "audit-trade-fees",
            "audit-order-limits",
            "audit-c2c",
            "audit-withdrawals",
        ]:
            f.cli(cmd)
        print(
            "Reservation 40 -> 30 -> 0, batch cancelled, 260 USDT left, 0.019 ETH sent on private chain; old device revoked."
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
