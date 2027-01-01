"""Reassign many independently owned protected lots on two Rust workers while their owners read history."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from threading import Barrier
import argparse
import json
import sqlite3
import time
import uuid

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service


def run(writers, readers, rounds, price_protect=False):
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=2 * writers + 2)
        f = e.f
        qty = Decimal(".25")
        size = qty * rounds
        customers = []
        for n in range(writers):
            a, uid, _ = e.trader("protected-" + str(n), 300)
            b, _, _ = e.trader("reducing-" + str(n), 300)
            e.order(a, "buy", str(size), 100)
            e.order(b, "sell", str(size), 100)
            cid = f.api("/positions/risk?symbol=SOLUSDT", a)["selected"]["id"]
            plan = f.cmd(
                a,
                "position_exit",
                contract=cid,
                symbol="SOL",
                workingType="mark",
                sizeMode="all",
                followPosition=True,
                **(
                    dict(strategy="protectedFixed", priceProtect=True, ruleRevision="0")
                    if price_protect
                    else {}
                ),
                stopLoss={"trigger": "95", "execution": "market"},
            )["id"]
            customers.append((a, uid, b, cid, plan))
        maker, _, _ = e.trader("funded-replacement", str(100 + size * writers * 11))
        assert e.order(maker, "sell", str(size * writers), 101)["state"] == "open"
        peer = stack.enter_context(second_service(f))
        gate = Barrier(writers + readers + 1)

        def writer(n):
            _, _, t, cid, _ = customers[n]
            body = dict(
                kind="order",
                intent="close",
                contract=cid,
                venue="perp",
                symbol="SOL",
                side="buy",
                type="limit",
                price="101",
                quantity=str(qty),
                timeInForce="IOC",
                leverage=10,
            )
            samples = []
            gate.wait()
            for j in range(rounds):
                srv, other = (f, peer) if (j + n) % 2 else (peer, f)
                nonce = uuid.uuid4().hex
                start = time.perf_counter()
                res = srv.api("/command", t, body, nonce)
                samples.append(1000 * (time.perf_counter() - start))
                assert res["state"] == "filled" and res["filled"] == str(qty)
                if j % 8 == 0:
                    assert other.api("/command", t, body, nonce) == res
            return samples

        def reader(n):
            t, uid, _, _, plan = customers[n % writers]
            samples = []
            gate.wait()
            for j in range(rounds * 2):
                start = time.perf_counter()
                page = (peer if (n + j) % 2 else f).api(
                    "/positions/exits?strategy=all&limit=8&family=" + plan, t
                )
                samples.append(1000 * (time.perf_counter() - start))
                assert page["owner"] == uid and 1 <= len(page["items"]) <= 8
                assert all(
                    p["owner"] == uid and p["coverage"]["root"] == plan
                    for p in page["items"]
                )
            return samples

        with ThreadPoolExecutor(writers + readers) as pool:
            orders = [pool.submit(writer, i) for i in range(writers)]
            queries = [pool.submit(reader, i) for i in range(readers)]
            gate.wait()
            start = time.perf_counter()
            write_ms = [v for a in orders for v in a.result()]
            elapsed = time.perf_counter() - start
            read_ms = [v for a in queries for v in a.result()]
        tally = f.api("/staff/positions/exit-coverage/audit", e.admin)
        assert (
            tally["roots"],
            tally["transfers"],
            tally["active"],
            tally["mismatches"],
        ) == (writers, writers * rounds, writers * rounds, 0), tally
        with closing(sqlite3.connect(f.db)) as db:
            data = db.execute(
                "SELECT SUM(granted-delegated) FROM exit_coverage WHERE active=1 GROUP BY root"
            ).fetchall()
            assert data == [(int(size * 10**8),)] * writers
            assert db.execute(
                "SELECT COUNT(*) FROM perp_close_receipts"
            ).fetchone() == (writers * rounds,)
            _, owner, _, _, root = customers[0]
            explain = db.execute(
                "EXPLAIN QUERY PLAN SELECT g.seq,p.id FROM exit_plans p JOIN exit_coverage g ON g.plan=p.id WHERE g.root=? AND p.uid=? AND g.seq<? ORDER BY g.seq DESC LIMIT 9",
                (root, owner, 10000),
            ).fetchall()
            assert any("exit_coverage_root" in row[3] for row in explain), explain
            assert not db.execute("PRAGMA foreign_key_check").fetchone()
        burst = {}
        if price_protect:
            protected = writers * rounds

            def count(sql):
                with closing(sqlite3.connect(f.db)) as db:
                    return db.execute(sql).fetchone()[0]

            e.mark(94)
            e.case.wait_for(
                lambda: count(
                    "SELECT count(*) FROM exit_spread_levels WHERE active=1 AND held IS NOT NULL"
                )
                == protected
            )
            e.mark(96)
            assert (
                count(
                    "SELECT count(*) FROM exit_spread_levels WHERE matched IS NOT NULL"
                )
                == 0
            )
            e.mark(94)
            bidder, _, _ = e.trader(
                "价差放行后承接平仓", str(200 + size * writers * 15)
            )
            e.order(bidder, "buy", str(size * writers), 94)
            e.order(bidder, "buy", ".25", 97)
            started = time.perf_counter()
            e.order(maker, "sell", ".25", 97)
            e.case.wait_for(
                lambda: count(
                    "SELECT count(*) FROM exit_plans p JOIN orders o ON o.id=p.order_id WHERE p.state='triggered' AND o.state='filled'"
                )
                == protected
            )
            burst_ms = round((time.perf_counter() - started) * 1000, 2)
            with closing(sqlite3.connect(f.db)) as db:
                pairs = db.execute(
                    "SELECT count(DISTINCT held),count(DISTINCT matched),sum(o.quantity-o.remaining-o.stp_prevented) FROM exit_spread_levels l JOIN exit_plans p ON p.id=l.terms JOIN orders o ON o.id=p.order_id"
                ).fetchone()
                assert pairs == (1, 1, int(size * writers * 10**8)), pairs
                assert db.execute(
                    "SELECT count(*) FROM exit_spread_intake"
                ).fetchone() == (0,)
                for query, index in [
                    (
                        "SELECT seq FROM exit_spread_levels WHERE active=1 AND symbol='SOL' AND working='mark' AND above=0 AND target>=9400000000 AND held IS NULL",
                        "exit_spread_new_level",
                    ),
                    (
                        "SELECT seq FROM exit_spread_levels WHERE active=1 AND symbol='SOL' AND working='mark' AND above=0 AND target>=9400000000 AND held IS NOT NULL AND bps>=600",
                        "exit_spread_deferred",
                    ),
                ]:
                    plan = db.execute("EXPLAIN QUERY PLAN " + query).fetchall()
                    assert any(index in x[3] for x in plan), plan
            assert (
                f.api("/staff/positions/exit-coverage/audit", e.admin)["mismatches"]
                == 0
            )
            burst = dict(
                held=protected,
                qualified=protected,
                sharedPairs=2,
                closeBurstMs=burst_ms,
                closedSOL=str(size * writers),
            )
        e.case.tearDown()
        f.cli("audit-wallets")
        f.cli("audit-perp-closes")
        print(
            json.dumps(
                dict(
                    rustInstances=2,
                    protectedHolders=writers,
                    readers=readers,
                    matches=len(write_ms),
                    reads=len(read_ms),
                    carriedSOL=str(size * writers),
                    duplicates=writers * ((rounds + 7) // 8),
                    localMatchesPerSecond=round(len(write_ms) / elapsed, 1),
                    order=stats(write_ms),
                    read=stats(read_ms),
                    mismatches=tally["mismatches"],
                    **burst,
                )
            )
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--writers", type=int, default=8)
    parser.add_argument("--readers", type=int, default=16)
    parser.add_argument("--rounds", type=int, default=32)
    parser.add_argument(
        "--price-protect",
        action="store_true",
        help="Hold inherited exits on a wide spread, then clear them on one contract print.",
    )
    args = parser.parse_args()
    if (
        not 1 <= args.writers <= 16
        or not 1 <= args.readers <= 128
        or not 1 <= args.rounds <= 96
    ):
        parser.error("Use 1–16 writers, 1–128 readers and 1–96 rounds.")
    run(args.writers, args.readers, args.rounds, args.price_protect)
