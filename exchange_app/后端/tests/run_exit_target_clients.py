"""Set targets in the signed client. Match on a private book and reconcile the stored estimate."""

import json
import sqlite3
from contextlib import ExitStack, closing

from run_dual_reference import browser
from run_insurance_settlements import FundedExchange


def main():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f = lab.f
        owner, uid, account = lab.trader("trigger-owner", 300)
        peer, _, _ = lab.trader("trigger-peer", 300)
        maker, _, _ = lab.trader("trigger-book", 300)
        f.cmd(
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
        lab.mark(102)
        lab.order(maker, "buy", 1, "104.06")
        browser(f, account, flow="exit-targets")
        lab.mark(105)
        with closing(sqlite3.connect(f.db)) as db:
            [row] = db.execute(
                "SELECT p.state,p.leg,o.state,o.quantity,json_extract(c.result,'$.triggerEstimates') FROM exit_plans p JOIN commands c ON c.uid=p.uid AND json_extract(c.result,'$.id')=p.id JOIN orders o ON o.id=p.order_id WHERE p.uid=? AND json_type(c.result,'$.triggerEstimates')='object'",
                (uid,),
            ).fetchall()
            assert row[:4] == ("triggered", "takeProfit", "filled", 100000000), row
            goals = json.loads(row[4])
            assert (
                goals["takeProfit"]["net"] == "4.00797"
                and goals["stopLoss"]["net"] == "0.00997"
            ), goals
        for audit in (
            "audit-wallets",
            "audit-trade-fees",
            "audit-perp-closes",
            "audit-exit-coverage",
            "audit-perp-conditions",
        ):
            f.cli(audit)
        print(
            "Signed target exits, exact net, two clients, order settlement and five audits passed."
        )


if __name__ == "__main__":
    main()
