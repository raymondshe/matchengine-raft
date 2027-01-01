"""Private-chain funding, old trades, C2C, a mixed writer and an authenticated ledger handoff."""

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
    from test_c2c_express import ExpressCase
    from test_c2c_incoming import second_service
    from test_invites import Invites
    from test_ledger_recovery import command

    c = Invites()
    with ExitStack() as stack:
        with patch.object(fixture, "BIN", previous):
            c.setUp()
            stack.callback(c.doCleanups)
            f = c.f
            shop = ExpressCase()
            shop.f, shop.admin, shop.support = f, c.admin, c.agent
            lab = PayoutLab(f)
            stack.callback(lab.close)
            merchant, mid, _ = c.user("private-shop")
            seller, _, _ = c.user("private-maker")
            prior, _, _ = c.user("pre-program")
            fund_from_chain(c, lab.eth, merchant, "USDT", 1000)
            fund_from_chain(c, lab.eth, seller, "ETH", 1)
            fund_from_chain(c, lab.eth, prior, "USDT", 250)
            c.move(seller, "spot", 1, "ETH")
            c.move(prior, "spot", 230)
            f.cmd(prior, "set_xlan_mode", expected="0", mode="earn")
            c.publish(0, 1000)
            maker = c.order(seller, "sell", "1", 2000)["id"]
            assert c.order(prior, "buy", ".1", 2000)["state"] == "filled"
            old = f.api("/fees/xlan", prior)["items"][0]
            ticket = f.cmd(
                prior,
                "ticket",
                receipt={"type": "xlan", "id": old["id"]},
                body="核对升级前的成交",
            )["id"]
            path = "/tickets/" + ticket + "/messages"
            initial = f.api(path, prior)["caseReceipt"]
            wallets = c.me(prior)["wallets"]
            f.stop()
        assert c.sql(
            "SELECT COUNT(*) FROM sqlite_schema WHERE name='invite_members'"
        ) == [(0,)]
        for name in ["audit-wallets", "audit-trade-fees"]:
            assert command(f, name)["mismatches"] == 0
        f.start()
        assert not c.mine()["policy"]["active"] and wallets == c.me(prior)["wallets"]
        assert f.api(path, prior)["caseReceipt"] == initial
        c.prepare()
        assert c.desk()["policy"]["afterFill"] == "1"
        buy_from_merchant(shop, merchant, mid, c.b)
        assert c.view()["items"] == []
        c.move(c.b, "spot", 275)
        before = c.me(c.b)["wallets"]
        with patch.object(fixture, "BIN", previous), second_service(f) as older:
            older.cmd(
                c.b,
                "order",
                side="buy",
                type="limit",
                venue="spot",
                symbol="ETH",
                quantity=".05",
                price="2000",
                want=500,
            )
        assert c.sql("SELECT remaining FROM orders WHERE id=?", (maker,)) == [
            (90000000,)
        ]
        assert before == c.me(c.b)["wallets"] and not c.desk()["items"]
        assert c.order(c.b, "buy", ".05", 2000)["state"] == "filled"
        rec = c.view()["items"][0]
        assert (
            rec["amount"] == "0.000002" and c.mine()["items"][0]["amount"] == "0.000003"
        )
        tid = f.cmd(
            c.b,
            "ticket",
            receipt={"type": "invite", "id": rec["id"]},
            body="请核对返费",
        )["id"]
        ref = "/tickets/" + tid + "/messages"
        snapshot = f.api(ref, c.b)["caseReceipt"]
        c.retire(c.code)
        sec = keys(f)
        f.stop()
        handoff(f, *sec)
        c.host.db = f.db
        assert c.view()["items"] == [rec] and c.mine()["summary"]["live"] == 0
        assert f.api(ref, c.b)["caseReceipt"] == snapshot
        assert (
            c.me(prior)["wallets"] == wallets
            and f.api(path, prior)["caseReceipt"] == initial
        )
        assert c.order(c.b, "buy", ".05", 2000)["state"] == "filled"
        assert c.mine()["summary"]["totals"][0]["inviter"] == "0.000006"
        c.verify(2)
        f.cli("audit-c2c")
        print(
            "Pre-upgrade trade and support preserved. Older writer refused. Private ERC20, three C2C releases, signed handoff, two payouts and both wallets reconciled."
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
