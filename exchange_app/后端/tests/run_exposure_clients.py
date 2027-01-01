"""Read-only scenarios on a signed H5 and administrator client, followed by one reviewed reduction."""

import sqlite3
from contextlib import ExitStack, closing

from run_dual_reference import browser
from run_insurance_settlements import FundedExchange


def main():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f = lab.f
        c = lab.case
        a, uid, account = lab.trader("risk-client")
        b, _, _ = lab.trader("risk-peer")
        maker, _, _ = lab.trader("risk-maker")
        lab.mark(100)
        lab.order(a, "buy", 1, 100)
        lab.order(b, "sell", 1, 100)
        first = f.api("/positions/risk?symbol=SOLUSDT", a)["selected"]["id"]
        c.order(a, "buy", "1", 102, venue="perp", sym="SOL", leverage=5)
        lab.order(b, "sell", 1, 102)
        c.order(a, "sell", "1", 100, venue="perp", sym="SOL", leverage=2)
        lab.order(b, "buy", 1, 100)
        locked = c.order(
            a,
            "sell",
            ".2",
            105,
            venue="perp",
            sym="SOL",
            leverage=10,
            intent="close",
            contract=first,
        )
        lab.order(maker, "buy", 2, 100)
        before = f.api(
            "/positions/exposure", a, {"scenario": {"kind": "move", "bps": -1000}}
        )
        assert before["total"]["trial"]["pnl"] == "-12", before["total"]
        assert before["groups"][0]["available"] == "1.8"
        browser(f, account, flow="exposure", uid=uid)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT direction,quantity FROM position_reductions"
            ).fetchall() == [("long", 90000000)]
            assert db.execute(
                "SELECT state,remaining FROM orders WHERE id=?", (locked["id"],)
            ).fetchone() == ("open", 20000000)
        f.cli("audit-wallets")
        f.cli("audit-trade-fees")
        print(
            "Verified reviewed reduction of 0.9 SOL and unchanged 0.2 SOL close reservation."
        )


if __name__ == "__main__":
    main()
