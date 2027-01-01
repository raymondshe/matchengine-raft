"""Private C2C purchase -> FIFO bids -> iceberg refill -> signed restoration -> local ETH payout."""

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
    from test_iceberg import ice

    ROOT = "/orders/iceberg"

    with ExitStack() as stack:
        with patch.object(fixture, "BIN", previous):
            case = ExpressCase()
            case.setUp()
            stack.callback(case.doCleanups)
            f = case.f
            lab = PayoutLab(f)
            stack.callback(lab.close)
            merchant, mid, _ = case.user("ice-shop")
            a, _, _ = case.user("ice-owner")
            b, _, _ = case.user("ice-maker")
            second, _, _ = case.user("legacy-buyer")
            fund_from_chain(case, lab.eth, second, "USDT", 100)
            case.move(second, "spot", 100)
            fund_from_chain(case, lab.eth, merchant, "USDT", 1000)
            fund_from_chain(case, lab.eth, b, "ETH", 1)
            buy_from_merchant(case, merchant, mid, a)
            case.move(a, "spot", 300)
            case.move(b, "spot", 1, "ETH")
            original = case.order(a, "buy", ".01", 1700)["id"]
            late = case.order(second, "buy", ".01", 1700)["id"]
            old = f.cmd(
                a,
                "ticket",
                receipt={"type": "order", "id": original},
                body="核对该笔买单",
            )["id"]
            path = "/tickets/" + old + "/messages"
            proof = f.api(path, a)["caseReceipt"]["initial"]
            money = case.me(a)["wallets"]
            f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*) FROM sqlite_schema WHERE name='iceberg_receipts'"
            ).fetchone() == (0,)
        f.start()
        assert (
            case.me(a)["wallets"] == money
            and f.api(path, a)["caseReceipt"]["initial"] == proof
        )
        assert f.api(ROOT, a)["items"] == []
        assert original in [o["id"] for o in case.me(a)["orders"]]
        assert late in [o["id"] for o in case.me(second)["orders"]]
        case.order(b, "sell", ".015", 1700)
        assert case.wallet(a, "spot", "ETH") == D(".01") and case.wallet(
            second, "spot", "ETH"
        ) == D(".005")
        f.cmd(second, "cancel_order", id=late)
        nonce = uuid.uuid4().hex
        submit = ice(side="buy", quantity="0.025", icebergQty="0.005")
        receipt = f.api("/command", a, submit, nonce)
        target = receipt["id"]
        peer = case.order(second, "buy", ".005", 2000)["id"]
        case.order(b, "sell", ".006", 2000)

        def read():
            return f.api(ROOT + "?id=" + target, a)["items"][0]

        before = read()
        assert before["iceberg"]["part"] == 2 and before["reserve"] == "40"
        assert (
            before["remaining"] == "0.02" and before["iceberg"]["visibleQty"] == "0.005"
        )
        assert f.api("/depth?source=venue-spot&symbol=ETHUSDT")["bids"] == [
            ["2000", "0.009"]
        ]
        case_id = f.cmd(
            a,
            "ticket",
            receipt={"type": "order", "id": target},
            body="帮我核对冰山委托排队顺序",
        )["id"]
        linked = "/tickets/" + case_id + "/messages"
        cust = f.api(linked, a)["caseReceipt"]["current"]
        assert cust["iceberg"] == before["iceberg"]
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert before == read() and f.api("/command", a, submit, nonce) == receipt
        assert f.api(path, a)["caseReceipt"]["initial"] == proof
        assert f.api(linked, a)["caseReceipt"]["initial"] == cust
        case.order(b, "sell", ".009", 2000)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT buy,quantity FROM fills WHERE price=200000000000 ORDER BY seq"
            ).fetchall() == [
                (target, 500000),
                (peer, 100000),
                (peer, 400000),
                (target, 500000),
            ]
        assert read()["iceberg"]["part"] == 3
        f.cmd(a, "cancel_order", id=target)
        assert f.api(linked, a)["caseReceipt"]["current"]["filled"] == "0.01"
        assert case.wallet(a, "spot", field="held") == 0
        assert case.wallet(a, "spot") == 263 and case.wallet(a, "spot", "ETH") == D(
            ".02"
        )
        withdraw_remainder(case, lab, a)
        assert case.wallet(a, "spot", "ETH") == 0
        for cmd in [
            "audit-wallets",
            "audit-support",
            "audit-trade-fees",
            "audit-order-limits",
            "audit-c2c",
            "audit-withdrawals",
        ]:
            f.cli(cmd)
        print(
            "Upgrade preserved FIFO, bid and support. Signed recovery resumed replenishment. C2C 300 USDT to 263 USDT plus private delivery 0.019 ETH, fee 0.001 ETH."
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
