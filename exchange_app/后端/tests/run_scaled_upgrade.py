"""Private C2C purchase -> FIFO bids -> scaled orders -> signed restoration -> local ETH payout."""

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
    from test_email_security import new_device
    from test_scaled import ROOT, confirm, spec

    with ExitStack() as stack:
        with patch.object(fixture, "BIN", previous):
            case = ExpressCase()
            case.setUp()
            stack.callback(case.doCleanups)
            f = case.f
            lab = PayoutLab(f)
            stack.callback(lab.close)
            merchant, mid, _ = case.user("scaled-shop")
            a, _, cred = case.user("scaled-owner")
            b, _, _ = case.user("scaled-maker")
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
            old = f.cmd(a, "ticket", receipt={"type": "order", "id": original}, body="核对该笔买单")["id"]
            path = "/tickets/" + old + "/messages"
            proof = f.api(path, a)["caseReceipt"]["initial"]
            money = case.me(a)["wallets"]
            f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT count(*) FROM sqlite_schema WHERE name='scaled_orders'").fetchone() == (
                0,
            )
        f.start()
        assert case.me(a)["wallets"] == money and f.api(path, a)["caseReceipt"]["initial"] == proof
        assert f.api(ROOT, a)["items"] == []
        assert original in [o["id"] for o in case.me(a)["orders"]]
        assert late in [o["id"] for o in case.me(second)["orders"]]
        case.order(b, "sell", ".015", 1700)
        assert case.wallet(a, "spot", "ETH") == D(".01") and case.wallet(second, "spot", "ETH") == D(".005")
        f.cmd(second, "cancel_order", id=late)
        q = f.api(ROOT + "/preview", a, spec())
        key = uuid.uuid4().hex
        result = f.api("/command", a, confirm(q), key)
        i = result["id"]

        def detail():
            r = f.api(ROOT + "/detail?id=" + i, a)
            return r["batch"], r["items"]

        case.order(b, "sell", ".005", 2000)
        part = detail()
        assert part[1][2]["remaining"] == "0.005" and part[0]["execution"]["held"] == "47"
        ticket = f.cmd(a, "ticket", receipt={"type": "scaled", "id": i}, body="分批委托成交核对")["id"]
        linked = "/tickets/" + ticket + "/messages"
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert detail() == part and f.api("/command", a, confirm(q), key) == result
        assert f.api(path, a)["caseReceipt"]["initial"] == proof
        assert f.api(linked, a)["caseReceipt"]["current"]["open"] == 3
        print("C2C 300 USDT, FIFO bids, three live legs, partial fill and support restored.", flush=True)
        case.order(b, "sell", ".005", 2000)
        assert f.cmd(a, "scaled_cancel", id=i)["count"] == 2
        assert f.api(linked, a)["caseReceipt"]["current"]["filled"] == "0.01"
        assert case.wallet(a, "spot", field="held") == 0
        assert case.wallet(a, "spot") == 263 and case.wallet(a, "spot", "ETH") == D(".02")
        withdraw_remainder(case, lab, a)
        assert case.wallet(a, "spot", "ETH") == 0
        stale = f.api(ROOT + "/preview", a, spec(lower="1500", upper="1900"))
        marker = f.device
        nxt = new_device()
        login = f.api("/login", data={**cred, **f.email_proof("device", cred, nxt)}, device=nxt)
        f.api(ROOT, a, want=401)
        f.device = nxt
        a = login["token"]
        f.api("/command", a, confirm(stale), uuid.uuid4().hex, want=422)
        assert detail()[0]["state"] == "partial"
        f.device = marker
        report = f.api("/staff/ledger/audit", case.admin)
        assert (report["scaledBatches"], report["scaledOrders"], report["mismatches"]) == (1, 3, 0)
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
            "Restored: 1 finished level, 263 USDT, 0.019 ETH delivered privately. Old session and stale preview rejected."
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
