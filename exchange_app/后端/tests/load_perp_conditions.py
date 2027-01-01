"""Measure a bounded, funded local book when many customer conditions cross one actual trade."""

import argparse
import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from run_insurance_settlements import FundedExchange
from test_ledger_recovery import command


def run(count, owners):
    if owners < 2 or owners > 20 or not owners <= count <= owners * 200:
        raise ValueError("choose 2–20 owners, each with up to 200 pending entries")
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=owners + 3)
        f = e.f
        customers = [
            e.trader("conditional-volume-" + str(i), 2000)[0] for i in range(owners)
        ]
        seller, _, _ = e.trader("conditional-volume-seller", count * 3 + 200)
        driver, _, _ = e.trader("conditional-volume-source", 100)
        e.order(seller, "sell", ".1", 100)
        e.order(driver, "buy", ".1", 100)
        groups = list(range(count))

        def place(i):
            t = customers[i % owners]
            nonce = uuid.uuid4().hex
            body = dict(
                venue="perp",
                symbol="SOL",
                workingType="contract",
                side="buy",
                direction="above",
                quantity="0.1",
                triggerPrice="102",
                type="limit",
                priceMatch="OPPONENT",
                leverage=5,
                timeInForce="IOC",
                priceProtect=True,
                ruleRevision="0",
            )
            started = time.monotonic()
            ack = f.cmd(t, "perp_conditional", nonce=nonce, **body)
            latency = (time.monotonic() - started) * 1000
            assert ack["conditional"]["state"] == "armed"
            if i % 16 == 0:
                assert f.cmd(t, "perp_conditional", nonce=nonce, **body) == ack
            return latency

        with ThreadPoolExecutor(16) as pool:
            start = time.monotonic()
            timings = sorted(pool.map(place, groups))
        registration = time.monotonic() - start
        assert all(e.case.wallet(t, "futures", field="held") == 0 for t in customers)
        e.order(seller, "sell", str(Decimal(count + 1) / 10), 102)
        start = time.monotonic()
        e.order(driver, "buy", ".1", 102)
        initial = (time.monotonic() - start) * 1000
        with closing(sqlite3.connect(f.db)) as db:
            db.execute("PRAGMA busy_timeout=6000")
            e.case.wait_for(
                lambda: db.execute(
                    "SELECT COUNT(*) FROM perp_conditional_orders WHERE state='triggered'"
                ).fetchone()[0]
                == count,
                80,
            )
            samples, children, filled, total, lag = (
                db.execute("""SELECT COUNT(DISTINCT p.event),COUNT(DISTINCT p.child),COUNT(DISTINCT f.seq),SUM(f.quantity),
                MAX(f.created*1000+f.subsecond_ms-e.trade_ms) FROM perp_conditional_orders p JOIN perp_condition_events e ON e.seq=p.event JOIN fills f ON f.buy=p.child""").fetchone()
            )
            assert (samples, children, filled, total) == (
                1,
                count,
                count,
                count * 10**7,
            )
            assert not db.execute("SELECT 1 FROM perp_conditional_dispatch").fetchone()
            sequence = db.execute(
                "SELECT o.seq FROM perp_conditional_orders p JOIN orders o ON o.id=p.child ORDER BY p.seq"
            ).fetchall()
            assert sorted(sequence) == sequence
        for audit in (
            "audit-perp-conditions",
            "audit-price-matches",
            "audit-wallets",
            "audit-trade-fees",
            "audit-insurance",
        ):
            assert command(f, audit)["mismatches"] == 0, audit
        print(
            json.dumps(
                {
                    "customers": owners,
                    "simultaneousSubmitters": 16,
                    "conditions": count,
                    "retried": (count + 15) // 16,
                    "registrationsPerSecond": round(count / registration, 2),
                    "registrationP95Ms": round(timings[int((count - 1) * 0.95)], 2),
                    "triggeringOrderAckMs": round(initial, 2),
                    "lastFillAfterObservedTradeMs": lag,
                    "actualChildren": children,
                    "matchedQuantity": str(Decimal(total) / 10**8),
                    "mismatches": 0,
                }
            )
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--conditions", type=int, default=256)
    parser.add_argument("--owners", type=int, default=8)
    args = parser.parse_args()
    run(args.conditions, args.owners)
