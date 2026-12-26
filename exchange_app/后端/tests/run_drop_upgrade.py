"""Upgrade existing XLAN holders and reconcile the first post-upgrade airdrop."""
import argparse
import os
from pathlib import Path
from unittest.mock import patch
import uuid


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from test_xlan_drop import Drops, BASE
    from test_ledger_recovery import command

    case = Drops()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            case.prepare()
            f = case.f
            before = [case.page(token)["items"] for token in (case.b, case.s)]
            origin = before[0][0]["id"]
            ref = dict(type="xlan", id=origin)
            ticket = f.cmd(case.b, "ticket", receipt=ref, body="请核对本次星澜币到账")["id"]
            path = "/tickets/" + ticket + "/messages"
            card = f.api(path, case.b)["caseReceipt"]
            wallets = case.me(case.b)["wallets"]
            f.stop()

        # The first normal start migrates the support table and installs both new tables.
        f.start()
        assert f.api(path, case.b)["caseReceipt"] == card
        assert case.me(case.b)["wallets"] == wallets
        assert f.api(BASE, case.b)["items"] == []
        quote = case.preview(budget="3.00000001", hours=720)
        assert quote["terms"]["holders"] == 2 and quote["terms"]["refund"] == "0.00000001"
        key = str(uuid.uuid4())
        published = case.post(quote, nonce=key)
        case.wait(published["id"])
        first, second = [case.records(token)[0] for token in (case.b, case.s)]
        assert (first["amount"], second["amount"]) == ("2", "1")
        basis = f.api(BASE + "/basis?id=" + first["id"], case.b)
        assert basis["items"][0]["source"] == origin
        ref = dict(type="xlan_drop", id=first["id"])
        new = f.cmd(case.b, "ticket", receipt=ref, body="核对升级后的空投到账")["id"]
        f.stop()
        assert command(f, "audit-wallets")["dropReceipts"] == 2
        f.start()
        assert case.post(quote, nonce=key) == published
        assert f.api(path, case.b)["caseReceipt"] == card
        assert f.api("/tickets/" + new + "/messages", case.b)["caseReceipt"]["current"]["credit"] == first["credit"]
        assert [case.page(token)["items"] for token in (case.b, case.s)] == before
        assert case.records(case.b) == [first] and case.records(case.s) == [second]
        case.audit(2)
        print("Previous XLAN balances and source receipts preserved. Two credits, one refund, both support records and restart retry verified.")
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
