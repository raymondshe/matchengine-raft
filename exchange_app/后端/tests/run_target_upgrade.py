"""Upgrade, signed hand-off with open positions, and protected partial-to-full settlement, all private."""

import argparse
import os
from contextlib import ExitStack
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
    from test_c2c_express import ExpressCase
    from test_email_security import new_device
    from test_pnl_targets import ROOT, Targets

    with ExitStack() as stack:
        with patch.object(fixture, "BIN", previous):
            case = ExpressCase()
            case.setUp()
            stack.callback(case.doCleanups)
            f = case.f
            lab = PayoutLab(f)
            stack.callback(lab.close)
            merchant, mid, _ = case.user("target-shop")
            owner, uid, creds = case.user("target-owner")
            peer, pid, _ = case.user("target-counter")
            seller, _, _ = case.user("target-spot")
            fund_from_chain(case, lab.eth, merchant, "USDT", 1000)
            fund_from_chain(case, lab.eth, peer, "USDT", 400)
            fund_from_chain(case, lab.eth, seller, "ETH", 1)
            buy_from_merchant(case, merchant, mid, owner)
            for t in [owner, peer]:
                case.move(t, "futures", 260)
            case.move(seller, "spot", 1, "ETH")
            case.move(owner, "spot", 40)
            case.order(owner, "buy", ".02", 2000)
            assert case.order(seller, "sell", ".02", 2000)["state"] == "filled"
            trade = Targets()
            trade.f, trade.admin, trade.support = f, case.admin, case.support
            trade.owner, trade.uid, trade.peer, trade.pid = owner, uid, peer, pid
            lot = trade.lot("buy", "SOL", "1", 100)
            opened = trade.limit(owner, "ETH", "buy", ".02", 1900)["id"]
            r = {"type": "reserve", "id": "order:" + opened}
            ticket = f.cmd(owner, "ticket", receipt=r, body="联调冻结委托")["id"]
            link = "/tickets/" + ticket + "/messages"
            prior = f.api(link, owner)["caseReceipt"]
            money = case.me(owner)["wallets"]
            f.stop()
        assert trade.sql(
            "SELECT COUNT(*) FROM sqlite_schema WHERE name='pnl_targets'"
        ) == [(0,)]
        f.start()
        assert trade.read()["status"]["lots"] == 1 and not trade.read()["items"]
        assert (
            money == case.me(owner)["wallets"]
            and prior == f.api(link, owner)["caseReceipt"]
        )
        k = trade.arm()
        target_link = (
            "/tickets/"
            + f.cmd(
                owner,
                "ticket",
                receipt={"type": "pnl_target", "id": k},
                body="联调全平计划",
            )["id"]
            + "/messages"
        )
        snapshot = f.api(target_link, owner)["caseReceipt"]
        assert snapshot["current"]["state"] == "armed"
        trade.limit(peer, "SOL", "buy", "1", 101, intent="close", contract=lot)
        sec = keys(f)
        f.stop()
        handoff(f, *sec)
        assert trade.read()["status"]["active"] == k
        assert f.api(target_link, owner)["caseReceipt"] == snapshot
        assert case.me(owner)["wallets"] == money
        print(
            "Old receipt and position retained across upgrade. Active plan and collateral restored after signed hand-off.",
            flush=True,
        )
        f.perp_prices["SOL"] = 104
        f.index_prices["SOL"] = 104
        trigger, exec_report = trade.result(k)
        assert (
            trigger["trigger"]["total"],
            trigger["release"],
            trigger["residual"],
        ) == ("4", "7.6", 0)
        assert exec_report["totals"][0]["filled"] == "1"
        assert f.api(link, owner)["caseReceipt"]["current"]["state"] == "released"
        proof = f.api(target_link, owner)["caseReceipt"]
        assert (
            proof["initial"] == snapshot["initial"]
            and proof["current"]["state"] == "profit"
        )
        assert case.wallet(owner, "futures") == 261
        assert case.wallet(peer, "futures") == 259
        assert trade.read()["status"]["lots"] == 0
        withdraw_remainder(case, lab, owner)
        marker = f.device
        nxt = new_device()
        token = f.api(
            "/login", data={**creds, **f.email_proof("device", creds, nxt)}, device=nxt
        )["token"]
        f.api(ROOT, owner, want=401)
        f.device = nxt
        assert f.api(ROOT, token)["items"][0] == trigger
        assert f.api(target_link, token)["caseReceipt"] == proof
        f.device = marker
        trade.verify()
        for name in [
            "audit-perp-closes",
            "audit-trade-fees",
            "audit-order-limits",
            "audit-spot-settlements",
        ]:
            f.cli(name)
        print(
            "Funded C2C +300, spot -40, trigger +4, fill +1, balance 261 USDT, signed private ETH payout 0.019, old device denied, receipts reconciled."
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
