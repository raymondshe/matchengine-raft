"""Exercise signed account notices against a disposable local-chain ledger."""

import sqlite3
from contextlib import ExitStack, closing

from run_dual_reference import browser
from run_insurance_settlements import FundedExchange
from run_spot_order_lists import fund_from_chain
from test_ledger_recovery import command
from test_pay_refunds import Refunds


def run():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f, case = lab.f, lab.case
        a, uid, account = lab.trader("notice-owner", 500)
        b, bid, _ = lab.trader("notice-peer", 500)
        case.move(a, "funding", 300, source="futures")
        case.move(a, "spot", 100)
        case.move(a, "margin:ETH", 100)
        seller, _, _ = case.user("notice-spot-peer")
        fund_from_chain(case, lab.node, seller, "ETH", 1)
        case.move(seller, "spot", 1, "ETH")
        f.cmd(
            lab.admin,
            "set_trade_fees",
            venue="spot",
            symbol="ETH",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )
        f.cmd(
            a, "set_xlan_mode", mode="earn", expected=f.api("/fees/xlan", a)["revision"]
        )
        for wallet in ["spot", "margin"]:
            case.order(seller, "sell", ".02", 2000)
            case.order(a, "buy", ".02", 2000, wallet=wallet)
        lab.order(a, "buy", 1, 100)
        lab.order(b, "sell", 1, 100)
        lot = case.me(a)["contracts"][0]["id"]
        for t, side in [(a, "sell"), (b, "buy")]:
            case.order(
                t,
                side,
                "1",
                102,
                venue="perp",
                sym="SOL",
                intent="close",
                contract=lot,
                leverage=10,
            )
        helper = Refunds()
        helper.f, helper.a, helper.b, helper.aid, helper.bid = f, a, b, uid, bid
        payment = helper.origin("12.3456789")
        returned = helper.post(
            *helper.proof(helper.preview(payment, "2.3456789")["terms"])
        )
        before = case.me(a)["wallets"]

        def rows():
            with closing(sqlite3.connect(f.db)) as db:
                return db.execute(
                    "SELECT * FROM wallets WHERE uid=? ORDER BY wallet,asset", (uid,)
                ).fetchall()

        start = rows()
        assert len(start) == len(before)
        assert (
            f.api("/notices?lane=funds", a)["items"][0]["item"]["ref"] == returned["id"]
        )
        browser(f, account, flow="account-notices")
        assert start == rows()
        f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*) FROM notice_state WHERE uid=? AND muted=0 AND through_seq>0",
                (uid,),
            ).fetchone() == (2,)
            assert db.execute(
                "SELECT count(*) FROM notice_seen WHERE uid=?", (uid,)
            ).fetchone() == (0,)
            assert db.execute(
                "SELECT count(*) FROM support_cases WHERE kind='order'"
            ).fetchone() == (1,)
        for domain in [
            "audit-wallets",
            "audit-support",
            "audit-trade-fees",
            "audit-spot-settlements",
            "audit-isolated-margin",
            "audit-perp-closes",
        ]:
            assert command(f, domain)["mismatches"] == 0
        print(
            "Personal cash, refund, margin, futures, XLAN, support and read markers verified. No balance changed."
        )


if __name__ == "__main__":
    run()
