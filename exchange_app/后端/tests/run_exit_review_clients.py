"""Two price levels, partial close, signed order support and desk reconciliation on an isolated EVM ledger."""

import sqlite3
from contextlib import ExitStack, closing

from run_dual_reference import browser
from run_insurance_settlements import FundedExchange


def main():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f = lab.f
        owner, uid, account = lab.trader("receipt-owner", 300)
        peer, _, _ = lab.trader("receipt-peer", 300)
        maker, _, _ = lab.trader("receipt-maker", 300)
        policy = f.cmd(
            lab.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=200,
            takerPpm=500,
            expected="0",
        )
        lab.order(owner, "buy", 1, 100)
        lab.order(peer, "sell", 1, 100)
        lot = f.api("/positions/risk?symbol=SOLUSDT", owner)["selected"]["id"]
        e = f.api(
            "/positions/calculator",
            owner,
            dict(
                symbol="SOL",
                contract=lot,
                exitRole="taker",
                sizeMode="available",
                targetMode="roi",
                target="40",
                triggerLeg="takeProfit",
                triggerSource="mark",
            ),
        )["triggerEstimate"]
        plan = f.cmd(
            owner,
            "position_exit",
            strategy="targetFixed",
            symbol="SOL",
            contract=lot,
            workingType="mark",
            sizeMode="all",
            feeRevision=policy["revision"],
            followPosition=True,
            takeProfit=dict(trigger=e["terms"]["trigger"], execution="market"),
            stopLoss=dict(trigger="95", execution="market"),
            triggerEstimates=dict(takeProfit=e),
        )
        lab.order(maker, "buy", "0.4", "103.5")
        lab.order(maker, "buy", "0.2", 103)
        lab.mark(105)
        page = f.api("/positions/exits/fills?plan=" + plan["id"], owner)
        assert (
            page["closeSettlement"]["exitReview"]["estimate"]["difference"]
            == "-0.435782"
        )
        browser(f, account, flow="exit-review")
        with closing(sqlite3.connect(f.db)) as db:
            row = db.execute(
                "SELECT json_extract(snapshot,'$.closeSettlement.exitReview.net'),json_extract(snapshot,'$.closeSettlement.exitReview.plan') FROM support_cases WHERE owner=? AND reference=? AND kind='order'",
                (uid, page["order"]),
            ).fetchall()
            assert row == [("1.969", plan["id"])], row
        for audit in (
            "audit-wallets",
            "audit-trade-fees",
            "audit-perp-closes",
            "audit-exit-coverage",
            "audit-perp-conditions",
            "audit-support",
        ):
            f.cli(audit)
        print(
            "Signed review, support exchange, preserved snapshot and six ledger checks passed."
        )


if __name__ == "__main__":
    main()
