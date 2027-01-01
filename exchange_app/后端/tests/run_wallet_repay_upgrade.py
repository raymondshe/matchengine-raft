"""Restore a multi-account repayment while its old isolated buy order is still open."""

import argparse
import os
import uuid
from decimal import Decimal as D
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_wallet_repay import BASE, Repayments, body, select

    case = Repayments()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f, t = case.f, case.a
            case.move(t, "margin:ETH", 100)
            order = case.order(
                t, "buy", "0.1", 1900, wallet="margin:ETH", sideEffectType="MARGIN_BUY"
            )["id"]
            case.setup_loan("SOL")
            old = f.cmd(
                t, "ticket", receipt=dict(type="order", id=order), body="核对逐仓挂单"
            )["id"]
            old_path = "/tickets/" + old + "/messages"
            ticket = f.api(old_path, t)["caseReceipt"]
            wallet = case.me(t)["wallets"]
            assert case.wallet(t, "margin:ETH", field="held") == 190
            assert (
                case.me(t)["marginAccounts"]["ETH"]["assets"]["USDT"]["principal"]
                == "90"
            )
            f.stop()
        assert case.sql(
            "SELECT count(*) FROM sqlite_schema WHERE name='margin_repay_lines'"
        ) == [(0,)]
        f.start()
        assert case.me(t)["wallets"] == wallet
        assert f.api(old_path, t)["caseReceipt"] == ticket
        assert case.history()["items"] == []
        case.move(t, "spot", 50)
        q = case.plan([select(), select("SOL", amount="30")])
        key = uuid.uuid4().hex
        r = case.post(q, key)
        assert r["cleared"] == 1
        assert case.wallet(t, "margin:ETH", field="held") == 190
        assert case.me(t)["marginAccounts"]["ETH"]["assets"]["USDT"]["owed"] == "0"
        total = case.wallet(t) + case.wallet(t, "spot")
        ref = dict(type="wallet_repay", id=r["id"])
        linked = f.cmd(t, "ticket", receipt=ref, body="核对这两笔借款")["id"]
        path = "/tickets/" + linked + "/messages"
        proof = f.api(path, t)["caseReceipt"]
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert case.post(q, key) == r
        assert f.api(BASE + "/resolve", t, body(q), key)["item"] == r
        assert case.history(reference=r["items"][0]["repayment"])["items"] == [r]
        assert f.api(path, t)["caseReceipt"] == proof
        assert f.api(old_path, t)["caseReceipt"] == ticket
        assert case.wallet(t) + case.wallet(t, "spot") == total
        case.wait_for(
            lambda: (f.api("/market?venue=spot&symbol=ETH")["mark"] or {}).get("fresh")
        )
        # An automatic cancellation repayment is limited to the original open lot.
        # A new loan cannot be retired by a later cancellation of the original order.
        case.borrow(amount="5")
        f.cmd(t, "cancel_order", id=order)
        assert (
            case.wallet(t, "margin:ETH") == 195
            and case.wallet(t, "margin:ETH", field="held") == 0
        )
        assert case.me(t)["marginAccounts"]["ETH"]["assets"]["USDT"]["principal"] == "5"
        result = case.post(case.plan([select(), select("SOL")], ["margin"]))
        assert result["cleared"] == 2
        assert case.wallet(t) + case.wallet(t, "spot") == total
        assert case.wallet(t, "margin:ETH") == 195 - D(result["items"][0]["paid"])
        case.audit(2, 4)
        print(
            "Legacy 190 USDT reserve, partial and full payments, two ticket types, restored retry and loan-specific cancellation passed"
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
