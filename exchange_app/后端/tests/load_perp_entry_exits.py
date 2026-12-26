"""Bounded local matching workload for many attached exits crossing the same index sample."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
import json
import sqlite3
import time
import uuid

from run_insurance_settlements import FundedExchange
from test_ledger_recovery import command
from test_order_limits import counts, rules, snapshot


def run(count):
    assert 2 <= count <= 512
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=4)
        holder, _, _ = e.trader("attached-liquidity-owner", count * 4 + 100)
        short, _, _ = e.trader("attached-passive-seller", count * 4 + 100)
        bidder, _, _ = e.trader("attached-exit-depth", count * 4 + 100)
        f = e.f
        original = f.api("/market?venue=perp&symbol=SOL")["rules"]["openOrderLimits"]["maximum"]
        needed = counts(max(original["orders"], 2 * count + 1), max(original["algo"], 2 * count))
        if needed != original:
            rules(f, e.admin, needed, scope="futures", symbol="SOL")
        total = str(Decimal(count) / 10)
        e.order(short, "sell", total, 100)

        def enter(i):
            key = uuid.uuid4().hex
            body = dict(
                venue="perp",
                symbol="SOL",
                type="limit",
                side="buy",
                price="100",
                quantity="0.1",
                leverage=5,
                entryExit={
                    "workingType": "mark",
                    "takeProfit": "105",
                    "stopLoss": "95",
                },
            )
            start = time.monotonic()
            ack = f.cmd(holder, "perp_entry_order", nonce=key, **body)
            latency = (time.monotonic() - start) * 1000
            if i % 8 == 0:
                assert f.cmd(holder, "perp_entry_order", nonce=key, **body) == ack
            assert ack["entryExit"]["state"] == "armed" and ack["filled"] == "0.1"
            return latency

        with ThreadPoolExecutor(8) as pool:
            begin = time.monotonic()
            elapsed = sorted(pool.map(enter, range(count)))
            opened = time.monotonic() - begin
        assert snapshot(f, holder, "futures", "SOL")["used"] == counts(2 * count, 2 * count)
        if needed != original:
            rules(f, e.admin, original, scope="futures", symbol="SOL")
        e.order(bidder, "buy", total, "104.90")
        f.prices["SOL"] = "105.00000001"
        with closing(sqlite3.connect(f.db)) as db:
            db.execute("PRAGMA busy_timeout=3000")
            e.case.wait_for(
                lambda: db.execute(
                    "SELECT COUNT(*) FROM perp_entry_exits WHERE state='triggered'"
                ).fetchone()[0]
                == count,
                85,
            )
            assert db.execute(
                "SELECT COUNT(DISTINCT contract),SUM(filled) FROM perp_entry_lots l JOIN perp_entry_attempts a ON a.seq=l.attempt WHERE l.child IS NOT NULL"
            ).fetchone() == (count, count * 10_000_000)
            assert db.execute(
                "SELECT COUNT(DISTINCT observed_ms) FROM perp_entry_attempts"
            ).fetchone() == (1,)
            sample_ms = db.execute(
                "SELECT MIN(observed_ms) FROM perp_entry_attempts"
            ).fetchone()[0]
            last_fill = db.execute(
                "SELECT MAX(f.created*1000+f.subsecond_ms) FROM perp_entry_lots l JOIN fills f ON f.sell=l.child"
            ).fetchone()[0]
        for audit in (
            "audit-entry-exits",
            "audit-order-limits",
            "audit-wallets",
            "audit-perp-closes",
            "audit-trade-fees",
        ):
            assert command(f, audit)["mismatches"] == 0
        print(
            json.dumps(
                {
                    "entries": count,
                    "concurrentEntryRequests": 8,
                    "repeatRequests": (count + 7) // 8,
                    "settledReductions": count,
                    "entryLimits": needed,
                    "limitsAtTrigger": original,
                    "entryOrdersPerSecond": round(count / opened, 1),
                    "entryP95Ms": round(elapsed[int((count - 1) * 0.95)], 2),
                    "singleMarkToLastFillMs": last_fill - sample_ms,
                    "sameSideLotsClosed": count,
                    "mismatches": 0,
                }
            )
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--groups", type=int, default=128)
    run(parser.parse_args().groups)
