"""Private deposits, C2C, legacy contracts, partial close, recovery and final delivery."""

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
    from test_c2c_express import ExpressCase
    from test_group_reduce import ROOT, command

    with ExitStack() as stack:
        with patch.object(fixture, "BIN", previous):
            case = ExpressCase()
            case.setUp()
            stack.callback(case.doCleanups)
            f = case.f
            lab = PayoutLab(f)
            stack.callback(lab.close)
            merchant, mid, _ = case.user("group-shop")
            a, _, _ = case.user("group-owner")
            b, _, _ = case.user("group-maker")
            fund_from_chain(case, lab.eth, merchant, "USDT", 1000)
            fund_from_chain(case, lab.eth, b, "USDT", 500)
            seller, _, _ = case.user("group-spot")
            fund_from_chain(case, lab.eth, seller, "ETH", 1)
            buy_from_merchant(case, merchant, mid, a)
            for token in [a, b, merchant]:
                case.move(token, "futures", 300)
            case.move(seller, "spot", 1, "ETH")
            case.wait_for(
                lambda: (f.api("/market?venue=perp&symbol=SOL")["mark"] or {}).get(
                    "fresh"
                )
            )

            def order(t, side, qty, price=100, **more):
                return case.order(
                    t, side, qty, price, venue="perp", sym="SOL", leverage=5, **more
                )["id"]

            for quantity in (1, 2):
                order(a, "buy", quantity)
                order(b, "sell", quantity)
            with closing(sqlite3.connect(f.db)) as db:
                lots = [
                    l[0]
                    for l in db.execute(
                        "SELECT id FROM contracts WHERE state='open' ORDER BY rowid"
                    )
                ]
            assert len(lots) == 2
            lock = order(a, "sell", ".2", 104, intent="close", contract=lots[0])
            old = f.cmd(
                a,
                "ticket",
                receipt={"type": "order", "id": lock},
                body="请核对预留的 0.2 SOL",
            )["id"]
            path = "/tickets/" + old + "/messages"
            proof = f.api(path, a)["caseReceipt"]["initial"]
            money = case.me(a)["wallets"]
            f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*) FROM sqlite_schema WHERE name='position_reductions'"
            ).fetchone() == (0,)
        f.start()
        assert case.me(a)["wallets"] == money
        assert f.api(path, a)["caseReceipt"]["initial"] == proof
        assert f.api(ROOT, a)["items"] == []

        def group():
            return f.api(ROOT + "/groups", a)["items"][0]

        assert group()["available"] == "2.8"
        order(merchant, "buy", 3)

        def plan(percent):
            return f.api(
                ROOT + "/preview",
                a,
                dict(
                    symbol="SOL",
                    direction="long",
                    allocation="proportional",
                    percent=percent,
                    bandBps=100,
                ),
            )

        nonce = uuid.uuid4().hex
        body = command(plan(50))
        receipt = f.api("/command", a, body, nonce)
        assert receipt["quantity"] == "1.4" and group()["locked"] == "0.2"
        ref = dict(type="position_reduce", id=receipt["id"])
        ticket = f.cmd(a, "ticket", receipt=ref, body="确认持仓余额")["id"]
        linked = "/tickets/" + ticket + "/messages"
        card = f.api(linked, a)["caseReceipt"]["current"]
        assert card["amount"] == "1.4" and card["positions"] == 2
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert f.api("/command", a, body, nonce) == receipt
        assert f.api(ROOT + "/resolve", a, body, nonce)["item"] == receipt
        assert f.api(path, a)["caseReceipt"]["initial"] == proof
        assert f.api(linked, a)["caseReceipt"]["initial"] == card
        assert (
            group()["available"] == "1.4"
            and case.wallet(a, "futures", field="held") == 32
        )
        f.cmd(a, "cancel_order", id=lock)
        f.api("/command", a, command(plan(100)), uuid.uuid4().hex)
        assert f.api(ROOT + "/groups", a)["items"] == []
        assert (
            case.wallet(a, "futures") == 300
            and case.wallet(a, "futures", field="held") == 0
        )
        case.move(a, "spot", 300, source="futures")
        case.order(seller, "sell", ".02", 2000)
        case.order(a, "buy", ".02", 2000)
        assert case.wallet(a, "spot") == 260 and case.wallet(a, "spot", "ETH") == D(
            ".02"
        )
        withdraw_remainder(case, lab, a)
        assert case.wallet(a, "spot", "ETH") == 0
        for check in (
            "audit-wallets",
            "audit-support",
            "audit-spot-settlements",
            "audit-perp-closes",
            "audit-trade-fees",
            "audit-order-limits",
            "audit-withdrawals",
            "audit-c2c",
        ):
            f.cli(check)
        print(
            "Private 300 USDT C2C, preserved protected lot, two reductions, replay after signed handoff, spot trade, 260 remaining and 0.019 ETH delivery reconciled"
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
