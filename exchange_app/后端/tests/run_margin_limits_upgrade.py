"""Validate old loans, an old support receipt, stale workers and signed ledger handoff."""

import argparse
import os
import uuid
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_c2c_incoming import second_service
    from test_ledger_recovery import command
    from test_margin_limits import Limits

    case = Limits()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f = case.f
            case.collateral(100, 0)
            receipt = case.draw(30)
            order = case.order(case.a, "buy", ".02", 1950, wallet="margin")["id"]
            old = f.cmd(
                case.a,
                "ticket",
                receipt={"type": "margin_interest", "id": receipt["id"]},
                body="核对原借款",
            )["id"]

            def proof(ticket):
                return f.api("/tickets/" + ticket + "/messages", case.a)["caseReceipt"]

            prior = proof(old)
            assert "leverageLimit" not in case.risk()
            assert case.wallet(case.a, "margin:ETH", field="held") == 39
            f.stop()
        for name in ["audit-wallets", "audit-isolated-margin", "audit-support"]:
            assert command(f, name)["mismatches"] == 0
        f.start()
        assert proof(old) == prior
        assert case.read()["factor"] == "3" and case.principal("USDT") == 30
        op = uuid.uuid4().hex
        change = case.cap("1.5", nonce=op)
        item = change["marginLimit"]
        before = case.wallet(case.a, "margin:ETH")
        with patch.object(fixture, "BIN", previous), second_service(f) as stale:
            stale.cmd(
                case.a, "borrow", asset="USDT", symbol="ETH", quantity="25", want=500
            )
            stale.cmd(
                case.a,
                "transfer",
                asset="USDT",
                quantity="45",
                want=500,
                **{"from": "margin:ETH", "to": "spot"},
            )
        assert (
            case.wallet(case.a, "margin:ETH") == before and case.principal("USDT") == 30
        )
        case.draw("25", want=422)
        case.move(case.a, "spot", 45, source="margin:ETH", want=422)
        case.draw("10")
        case.move(case.a, "spot", 5, source="margin:ETH")
        ref = {"type": "margin_limit", "id": item["id"]}
        ticket = f.cmd(case.a, "ticket", receipt=ref, body="核对杠杆上限")["id"]
        new = proof(ticket)
        assert new["current"] == item
        case.check(2)
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert case.cap("1.5", nonce=op, version="0") == change
        assert proof(old) == prior and proof(ticket) == new
        assert case.wallet(case.a, "margin:ETH", field="held") == Decimal("39")
        assert case.read()["factor"] == "1.5"
        case.wait_for(lambda: case.risk()["fresh"])
        case.draw("12", want=422)
        f.cmd(case.a, "cancel_order", id=order)
        f.cmd(case.a, "repay", symbol="ETH", asset="USDT", repayAll=True)
        case.draw("1")
        case.check(3)
        case.tearDown()
        print(
            "Legacy loan and support, stale writes rejected, signed recovery and reborrow passed."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
