"""Buy C2C USDT from a bonded merchant and settle a re-paired SOL position on a private EVM-funded exchange."""

from contextlib import ExitStack, closing
from decimal import Decimal
import json
import sqlite3

from run_convert import fund_customer
from run_insurance_settlements import FundedExchange
from test_ledger_recovery import command


def run():
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=8)
        c, f = e.case, e.f
        holder, uid, _ = fund_customer(e)
        c.move(holder, "futures", 60)
        short, _, _ = e.trader("opening-short", 200)
        successor, _, _ = e.trader("successor-short", 200)
        liquidity, _, _ = e.trader("closing-liquidity", 200)

        def order(token, side, quantity, price, **more):
            return c.order(
                token,
                side,
                quantity,
                price,
                sym="SOL",
                venue="perp",
                leverage=5,
                **more,
            )

        order(holder, "buy", "1", 100)
        assert order(short, "sell", "1", 100)["filled"] == "1"
        origin = f.api("/positions/risk?symbol=SOLUSDT", holder)["selected"]["id"]
        base = dict(
            symbol="SOL", contract=origin, workingType="mark", followPosition=True
        )
        target = f.cmd(
            holder,
            "position_exit",
            **base,
            sizeMode="fixed",
            quantity=".7",
            takeProfit=dict(
                trigger="105", execution="limit", price="105", timeInForce="IOC"
            ),
            stopLoss=dict(trigger="95", execution="market"),
        )["id"]
        trail = f.cmd(
            holder,
            "position_exit",
            **base,
            sizeMode="all",
            strategy="trailing",
            callbackRate="5",
            activationPrice="102",
        )["id"]

        def family(root):
            return f.api("/positions/exits?strategy=all&family=" + root, holder)[
                "items"
            ]

        e.mark(102)
        for qty in (".4", ".6"):
            order(successor, "sell", qty, 101)
            order(short, "buy", qty, 101, intent="close", contract=origin)

        def covered(plan):
            return sum(
                Decimal(r["coverage"]["cap"])
                for r in family(plan)
                if r["state"] == "armed"
            )

        assert covered(target) == Decimal(".7") and covered(trail) == 1
        assert {
            r["coverage"]["inheritedExtreme"]
            for r in family(trail)
            if r["coverage"]["parent"]
        } == {"102"}
        f.stop()
        f.start()
        order(liquidity, "buy", ".7", 105)
        e.mark(105)

        def total(plan):
            return sum(
                Decimal(r["order"]["filled"]) for r in family(plan) if r["order"]
            )

        c.wait_for(lambda: total(target) == Decimal(".7"))
        order(liquidity, "buy", ".3", 99)
        e.mark(99)
        c.wait_for(lambda: total(trail) == Decimal(".3"))
        for group in (target, trail):
            for fired in (row for row in family(group) if row["order"]):
                detail = f.api(
                    "/positions/exits?strategy=all&id=" + fired["id"], holder
                )
                assert detail["items"] == [fired]
                tick = fired["observedMs"] // 60000 * 60000
                minute = f.api(
                    f"/klines?source=venue-mark&symbol=SOLUSDT&interval=1m&startTime={tick}&endTime={tick + 59999}&limit=1"
                )
                assert len(minute) == 1 and minute[0][0] == tick
                assert (
                    Decimal(str(minute[0][3]))
                    <= Decimal(fired["observedPrice"])
                    <= Decimal(str(minute[0][2]))
                )
        cash = c.wallet(holder, "futures")
        assert (
            cash == Decimal("63.2") and c.wallet(holder, "futures", field="held") == 0
        )
        assert f.api("/positions/risk?symbol=SOLUSDT", holder)["count"] == 0
        balances = f.api("/positions/settlements", holder)["items"]
        assert sum(Decimal(r["realizedPnl"]) for r in balances) == Decimal("2.2")
        report = command(f, "audit-exit-coverage")
        assert (
            report["active"] == 0
            and report["roots"] == 2
            and report["transfers"] == 4
            and report["mismatches"] == 0
        ), report
        key = f.path / "coverage.agekey"
        recipient = command(f, "ledger-recovery-key", key)["recipient"]
        pin = command(f, "ledger-backup-authority")["authority"]
        archive, target_dir = f.path / "archive", f.path / "review"
        command(f, "backup-ledger", recipient, archive)
        assert (
            command(f, "restore-ledger", archive, pin, key, target_dir)["mismatches"]
            == 0
        )
        clone = target_dir / "exchange.sqlite3"
        assert command(f, "audit-exit-coverage", db=clone) == report
        with closing(sqlite3.connect(f.db)) as a, closing(sqlite3.connect(clone)) as b:
            for table in (
                "exit_plans",
                "exit_coverage",
                "trailing_terms",
                "contracts",
                "perp_close_receipts",
                "orders",
                "fills",
                "wallets",
                "movements",
            ):
                query = (
                    "SELECT * FROM "
                    + table
                    + " ORDER BY "
                    + ("plan_seq" if table == "trailing_terms" else "rowid")
                )
                assert a.execute(query).fetchall() == b.execute(query).fetchall(), table
            assert (
                a.execute(
                    "SELECT SUM(held) FROM wallets WHERE wallet='merchant_bond' AND asset='USDT'"
                ).fetchone()[0]
                == 100 * 10**8
            )
            assert (
                a.execute(
                    "SELECT COUNT(*) FROM exit_plans WHERE uid=? AND state='armed'",
                    (uid,),
                ).fetchone()[0]
                == 0
            )
        for name in ("audit-wallets", "audit-perp-closes", "audit-c2c"):
            f.cli(name)
        c.tearDown()
        print(
            json.dumps(
                dict(
                    c2cRails=3,
                    bondUSDT=100,
                    fundedUSDT=60,
                    initialSOL=1,
                    passiveTransfers=4,
                    takeProfitSOL=str(total(target)),
                    trailingStopSOL=str(total(trail)),
                    finalUSDT=str(cash),
                    duplicateCloses=0,
                    signedRestore="identical",
                    mismatches=report["mismatches"],
                )
            )
        )


if __name__ == "__main__":
    run()
