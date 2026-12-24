"""Read old support messages, attach on the new server and verify private recovery across two writers."""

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
    from run_spot_order_lists import buy_from_merchant, fund_from_chain
    from test_ledger_recovery import command
    from test_support_photos import Photos, key

    case = Photos()
    with ExitStack() as stack:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            stack.callback(case.doCleanups)
            f = case.f
            lab = PayoutLab(f)
            stack.callback(lab.close)
            merchant, mid, _ = case.user("media-shop")
            fund_from_chain(case, lab.eth, merchant, "USDT", 1000)
            buy_from_merchant(case, merchant, mid, case.a)
            move = case.move(case.a, "spot", 230)["id"]
            case.t = f.cmd(
                case.a,
                "ticket",
                receipt={"type": "transfer", "id": move},
                body="请核对划转",
            )["id"]
            case.root = "/tickets/" + case.t + "/images"
            case.claim()
            f.cmd(case.support, "message", id=case.t, body="请只发送已遮挡隐私的截图")
            original = case.history()
            wallets = case.me(case.a)["wallets"]
            f.stop()
        assert not case.sql("SELECT 1 FROM sqlite_schema WHERE name='support_photos'")
        assert command(f, "audit-support")["mismatches"] == 0
        f.start()
        assert original == case.history()
        k = key()
        first = case.upload(k=k)
        ack = case.upload(case.support)
        path = case.root + "/" + first["id"]
        source = f.api(path, case.support)
        assert case.history()["caseReceipt"] == original["caseReceipt"]
        case.verify(2)
        sec = keys(f)
        f.stop()
        handoff(f, *sec)
        assert f.api(path, case.support) == source
        assert original["caseReceipt"] == case.history()["caseReceipt"]
        assert case.upload(k=k) == first and case.resolve(k) == first
        assert case.history()["messages"][-1]["cursor"] == ack["id"]
        f.cmd(case.support, "unclaim_ticket", id=case.t)
        f.api(path, case.support, want=403)
        assert case.me(case.a)["wallets"] == wallets
        case.verify(2)
        f.cli("audit-c2c")
        print(
            "Private chain funding, three C2C releases, 230 USDT transfer, historic ticket, both photos, signed backup and post-handoff revocation verified."
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
