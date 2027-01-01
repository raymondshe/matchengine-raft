"""Real signed clients against a local Anvil chain and temporary Rust exchange."""

import sqlite3
from contextlib import ExitStack, closing

from run_dual_reference import browser
from run_insurance_settlements import FundedExchange
from run_spot_order_lists import fund_from_chain


def main():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f = lab.f
        owner, uid, account = lab.trader("cost-owner", 400)
        peer, _, _ = lab.trader("cost-peer", 400)
        for v, s in [("spot", "ETH"), ("perp", "SOL")]:
            f.cmd(
                lab.admin,
                "set_trade_fees",
                venue=v,
                symbol=s,
                makerPpm=500,
                takerPpm=1000,
                expected="0",
            )
        seller, _, _ = lab.case.user("cost-spot")
        fund_from_chain(lab.case, lab.node, seller, "ETH", ".1")
        lab.case.move(seller, "spot", ".1", "ETH")
        f.verify(
            owner,
            "ERC20",
            lab.transfer(f.cmd(owner, "address", network="ERC20")["address"], 250),
        )
        lab.case.move(owner, "spot", 250)
        lab.case.order(seller, "sell", ".1", 2000)
        for _ in range(20):
            lab.case.order(owner, "buy", ".005", 2000)
        f.cmd(owner, "set_xlan_mode", mode="earn", expected="0")
        lab.order(peer, "sell", 10, 100)
        lab.order(owner, "buy", 10, 100)
        f.cmd(
            owner,
            "set_xlan_mode",
            mode="auto",
            expected=f.api("/fees/xlan", owner)["revision"],
        )
        lab.order(peer, "sell", 2, 100)
        last = lab.order(owner, "buy", 2, 100)
        page = f.api("/fees/costs", owner)
        assert {r["asset"]: r["net"] for r in page["summary"]["currencies"]} == {
            "ETH": "0.0001",
            "USDT": "1.16",
        }, page
        assert len(page["items"]) == 20 and page["next"]
        assert page["items"][0]["order"] == last["id"]
        browser(f, account, flow="fee-costs", uid=uid)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*) FROM support_cases WHERE owner=? AND reference=? AND kind='order'",
                (uid, last["id"]),
            ).fetchone() == (1,)
        for audit in (
            "audit-wallets",
            "audit-trade-fees",
            "audit-spot-settlements",
            "audit-perp-closes",
            "audit-support",
        ):
            f.cli(audit)
        print("Signed fee costs, linked order ticket and five ledger checks passed.")


if __name__ == "__main__":
    main()
