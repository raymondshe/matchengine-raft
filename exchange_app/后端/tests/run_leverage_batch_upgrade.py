"""Upgrade a previous signed ledger with a live close, XLAN, fee and leverage receipts."""

import argparse
import os
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_c2c_express import ExpressCase
    from test_ledger_recovery import command
    from test_leverage_batches import BASE, intent, key
    from test_position_leverage import action, plan

    case = ExpressCase()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f = case.f
            a, uid, _ = case.user("prior-one")
            b, _, _ = case.user("prior-two")
            for t in (a, b):
                case.credit(t, 200)
                case.move(t, "futures", 150)
            f.cmd(a, "set_xlan_mode", mode="earn", expected="0")
            f.cmd(
                case.admin,
                "set_trade_fees",
                venue="perp",
                symbol="SOL",
                makerPpm=500,
                takerPpm=1000,
                expected="0",
            )
            pair = dict(venue="perp", sym="SOL", leverage=10)
            for _ in range(2):
                case.order(a, "buy", 1, 100, **pair)
                case.order(b, "sell", 1, 100, **pair)
            lot = f.api("/positions/risk?symbol=SOLUSDT", a)["selected"]["id"]
            change = f.cmd(a, "position_leverage", **action(plan(f, a, lot, 5)))
            order = case.order(
                a, "sell", ".2", 105, intent="close", contract=lot, **pair
            )["id"]
            awards = f.api("/fees/xlan", a)["items"]
            assert len(awards) == 2
            ticket = f.cmd(
                a,
                "ticket",
                receipt={"type": "position_leverage", "id": change["id"]},
                body="请核对原始杠杆",
            )["id"]
            chat = "/tickets/" + ticket + "/messages"
            initial = f.api(chat, a)["caseReceipt"]["initial"]
            before = case.me(a)["wallets"]
            f.stop()
        assert command(f, "audit-wallets")["mismatches"] == 0
        f.start()
        assert case.me(a)["wallets"] == before and case.me(a)["user"]["id"] == uid
        assert f.api(BASE, a)["items"] == []
        assert f.api("/positions/leverage/history", a)["items"] == [change]
        request = {
            "side": "long",
            "symbol": "SOL",
            "target": 3,
            "release": False,
            "contracts": [],
        }
        q = f.api(BASE + "/preview", a, request)
        r = f.api("/command", a, intent(q), key(q))
        assert len(r["lines"]) == 2 and r["owner"] == uid
        credentials = keys(f)
        f.stop()
        handoff(f, *credentials)
        assert f.api(chat, a)["caseReceipt"]["initial"] == initial
        assert f.api("/command", a, intent(q), key(q)) == r
        assert f.api("/fees/xlan", a)["items"] == awards
        assert f.api(BASE, a)["items"] == [r]
        assert f.api("/positions/leverage/history", a)["items"][-1] == change
        assert (
            next(x for x in case.me(a)["orders"] if x["id"] == order)["state"] == "open"
        )
        assert (
            f.api("/positions/risk?symbol=SOLUSDT", a)["selected"]["pendingClose"]
            == "0.2"
        )
        for name in [
            "audit-wallets",
            "audit-support",
            "audit-trade-fees",
            "audit-funding",
            "audit-perp-closes",
        ]:
            f.cli(name)
        print(
            "Upgrade and signed restore retained account, leverage receipt, partial close order, XLAN, fee awards, conversation and batch."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("previous", type=Path)
    p.add_argument("current", type=Path)
    args = p.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
