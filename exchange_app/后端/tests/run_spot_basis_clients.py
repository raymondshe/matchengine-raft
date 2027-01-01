"""Spot cost basis through signed customer, assigned agent and administration screens."""

import sqlite3
from contextlib import ExitStack, closing

from run_dual_reference import browser
from run_insurance_settlements import FundedExchange
from run_spot_order_lists import fund_from_chain


def main():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f = lab.f
        t = lab.case
        owner, uid, account = t.user("basis-client")
        seller, _, _ = t.user("basis-market")
        peer, _, _ = t.user("basis-peer")
        lab.deposit(owner, 250)
        lab.deposit(peer, 160)
        t.move(owner, "spot", 250)
        t.move(peer, "spot", 160)
        fund_from_chain(t, lab.node, seller, "ETH", ".11")
        t.move(seller, "spot", ".11", "ETH")
        f.cmd(
            lab.admin,
            "set_trade_fees",
            venue="spot",
            symbol="ETH",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )
        t.order(seller, "sell", ".04", 1900)
        t.order(seller, "sell", ".06", 2000)
        t.order(owner, "buy", ".1", 2000)
        t.order(peer, "buy", ".07", 2100)
        sale = t.order(owner, "sell", ".07", 2100)
        t.order(seller, "sell", ".01", 1990)
        t.order(owner, "buy", ".01", 1990)
        t.move(owner, "funding", ".035", "ETH", "spot")
        t.move(owner, "margin:ETH", ".035", "ETH")
        t.move(owner, "spot", ".035", "ETH", "margin:ETH")
        t.order(owner, "sell", ".01", 2250)
        snapshot = f.api("/wallets/spot-basis?asset=ETH", owner)
        s = snapshot["summary"]
        assert (s["total"], s["known"], s["held"], s["realized"], s["unpriced"]) == (
            "0.03989",
            "0.03989",
            "0.01",
            "10.71285986",
            "0",
        ), s
        assert s["cost"] == "79.75985986" and snapshot["items"][0]["carry"]["lots"] == 2
        browser(f, account, flow="spot-basis", uid=uid)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*) FROM support_cases WHERE owner=? AND reference=? AND kind='order'",
                (uid, sale["id"]),
            ).fetchone() == (1,)
            assert db.execute(
                "select max(seq) from movements where uid=? and asset='ETH' and wallet='spot'",
                (uid,),
            ).fetchone() == (int(snapshot["through"]),)
        for audit in (
            "audit-wallets",
            "audit-trade-fees",
            "audit-spot-settlements",
            "audit-support",
        ):
            f.cli(audit)
        print(
            "Signed buyer/seller costs, ETH wallets, ticket, unchanged balances and four audits passed."
        )


if __name__ == "__main__":
    main()
