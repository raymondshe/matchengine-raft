"""Carry a legacy transfer and an open order across upgrade and signed database handoff."""

import argparse
import os
import time
from pathlib import Path
from unittest.mock import patch


def run(previous, current, expiry):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_transfer_batches import Batches, leg

    case = Batches()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f = case.f
            t = case.a
            original = case.move(t, "spot", 200)
            order = f.cmd(
                t,
                "order",
                symbol="ETH",
                venue="spot",
                type="limit",
                price="1000",
                quantity="0.01",
                side="buy",
            )
            assert case.wallet(t, "spot", field="held") > 0
            ticket = f.cmd(
                t,
                "ticket",
                receipt={"type": "transfer", "id": original["id"]},
                body="确认之前账户划转",
            )["id"]
            path = "/tickets/" + ticket + "/messages"
            proof = f.api(path, t)["caseReceipt"]
            wallet = case.me(t)["wallets"]
            f.stop()
        assert case.sql(
            "SELECT count(*) FROM sqlite_schema WHERE name='transfer_batches'"
        ) == [(0,)]
        f.cli("audit-wallets")
        f.start()
        assert case.me(t)["wallets"] == wallet and case.history()["items"] == []
        assert f.api(path, t)["caseReceipt"] == proof
        planned = case.plan(
            [
                leg("futures", "20", "USDT", "spot"),
                leg("margin:ETH", "0.2", "ETH"),
                leg("spot", "0.001", "BTC"),
            ]
        )
        result = case.send(planned)
        sub = result["postings"][1]["reference"]
        room = f.cmd(
            t,
            "ticket",
            receipt={"type": "transfer", "id": sub},
            body="核对批次内的一笔交易",
        )["id"]
        linked = "/tickets/" + room + "/messages"
        snapshot = f.api(linked, t)["caseReceipt"]
        stale = case.plan()
        abandoned = case.plan()
        assert case.resolve(abandoned)["status"] == "abandoned"
        wallet = case.me(t)["wallets"]
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert case.me(t)["wallets"] == wallet
        assert case.send(planned) == result
        assert case.resolve(planned)["item"] == result
        assert case.history(reference=sub)["items"] == [result]
        assert (
            f.api(path, t)["caseReceipt"] == proof
            and f.api(linked, t)["caseReceipt"] == snapshot
        )
        case.send(abandoned, want=422)
        if expiry:
            time.sleep(max(0, stale["terms"]["expiresMs"] / 1000 - time.time() + 0.15))
            failed = case.send(stale, want=422)
            assert "过期" in failed["error"], failed.get("error")
            assert case.me(t)["wallets"] == wallet
        f.cmd(t, "cancel_order", id=order["id"])
        assert case.wallet(t, "spot", field="held") == 0
        assert case.wallet(t, "spot") == 180
        case.audit(1, 3)
        print(
            "Previous transfer, active order, recovery fence, signed handoff, journal and redacted receipt passed. Expiry checked:",
            expiry,
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("previous", type=Path)
    p.add_argument("current", type=Path)
    p.add_argument("--expiry", action="store_true")
    args = p.parse_args()
    run(
        args.previous.resolve(strict=True),
        args.current.resolve(strict=True),
        args.expiry,
    )
