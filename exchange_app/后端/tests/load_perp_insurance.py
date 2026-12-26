"""Shock a funded SOL order book while other clients trade and read their private receipts."""

import argparse
import json
import sqlite3
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal

from load_market import stats
from run_insurance_settlements import FundedExchange


ATOMS = 10**8


def check_book_and_wallets(database, book_quantity, paid, baseline, maker_ids):
    with closing(sqlite3.connect(database)) as db:
        matched = db.execute(
            "SELECT SUM(c.quantity) FROM perp_liquidations l "
            "JOIN contracts c ON c.id=l.contract WHERE l.route='book'"
        ).fetchone()[0]
        credits = db.execute(
            "SELECT SUM(free_delta) FROM movements WHERE reason='强平保险基金到账'"
        ).fetchone()[0]
        assert matched == int(book_quantity * ATOMS)
        assert credits == int(paid * ATOMS)

        if maker_ids:
            matched_makers = db.execute(
                "SELECT f.sell FROM perp_liquidations l JOIN fills f ON f.seq=l.fill_seq ORDER BY f.seq"
            ).fetchall()
            assert [row[0] for row in matched_makers] == maker_ids
            cancelled, refunded = db.execute("SELECT COUNT(*),SUM(released) FROM perp_liq_cancellations").fetchone()
            assert cancelled == len(maker_ids) and refunded == len(maker_ids) * 111_000_000

        sample, last_receipt = db.execute(
            "SELECT MIN(sample_ms), MAX(closed_ms) FROM perp_liquidations"
        ).fetchone()
        first_trade, last_trade = db.execute(
            "SELECT MIN(created*1000+subsecond_ms), MAX(created*1000+subsecond_ms) "
            "FROM fills WHERE venue='perp' AND symbol='ETH'"
        ).fetchone()
        assert first_trade < sample <= last_receipt < last_trade
        plan = db.execute(
            "EXPLAIN QUERY PLAN SELECT seq FROM perp_liquidations WHERE buyer=? "
            "AND seq<? ORDER BY seq DESC LIMIT 20", ("u", 999)
        ).fetchall()
        assert "perp_liq_buyer" in str(plan)
        if baseline:
            assert not db.execute("SELECT 1 FROM sqlite_schema WHERE name='perp_risk_runs'").fetchone()
            slices = 1
            first_sol, last_sol = db.execute("SELECT MIN(fill_seq),MAX(fill_seq) FROM perp_liquidations").fetchone()
        else:
            run, slices = db.execute(
                "SELECT seq,slices FROM perp_risk_runs WHERE symbol='SOL' AND stage='done' ORDER BY seq DESC LIMIT 1"
            ).fetchone()
            first_sol, last_sol = db.execute(
                "SELECT MIN(l.fill_seq),MAX(l.fill_seq) FROM perp_risk_receipts r "
                "JOIN perp_liquidations l ON l.contract=r.contract WHERE r.run=?", (run,)
            ).fetchone()
        interleaved = db.execute(
            "SELECT COUNT(*) FROM fills WHERE venue='perp' AND symbol='ETH' AND seq BETWEEN ? AND ?",
            (first_sol, last_sol)
        ).fetchone()[0]
        if baseline:
            assert interleaved == 0
        elif book_quantity > 32:
            assert slices > 1 and interleaved > 0, (slices, interleaved)
        return last_receipt - sample, slices, interleaved


def run(exchange, lots, baseline, single):
    fixture = exchange.f
    maker_ids = []
    target_book = Decimal(lots) / 10 if single else Decimal(lots) / 2 + Decimal(".5")
    capital = Decimal(64) if baseline else target_book * 2
    exchange.deposit(exchange.admin, capital)
    fixture.cmd(exchange.admin, "fund_insurance", symbol="SOL", quantity=str(capital))

    buyers = [exchange.trader("long" + str(i), 30000 if single and i == 0 else 3000)[0] for i in range(8)]
    sellers = [exchange.trader("short" + str(i), 30000 if single and i == 0 else 3000)[0] for i in range(8)]
    market_maker = exchange.trader("maker", 30000)[0]
    unrelated_traders = [exchange.trader("background" + str(i))[0] for i in range(8)]
    eth_seller = exchange.trader("liquidity", 10000)[0]
    if single:
        book_quantity = Decimal(lots) / 10
        residual = Decimal(".1")
        exchange.order(buyers[0], "buy", book_quantity + residual, 100)
        exchange.order(sellers[0], "sell", book_quantity + residual, 100)
        exchange.mark(105)
        for _ in range(lots):
            exchange.order(sellers[0], "sell", ".1", 111)
            maker_ids.append(exchange.order(market_maker, "sell", ".1", 112)["id"])
        expected_fills = lots
    else:
        book_quantity = Decimal(lots) / 2 + Decimal(".5")
        residual = Decimal(lots) - book_quantity
        for token in buyers:
            exchange.order(token, "buy", lots // len(buyers), 100)
        for i in range(lots):
            exchange.order(sellers[i % len(sellers)], "sell", 1, 100)
        exchange.mark(105)
        exchange.order(market_maker, "sell", book_quantity, 112)
        expected_fills = lots // 2 + 1
    exchange.case.order(eth_seller, "sell", "50", 2000, venue="perp", sym="ETH", leverage=10)

    stop = threading.Event()
    settled = threading.Event()
    ready = threading.Barrier(len(unrelated_traders) + 1)
    after_sample_trades = 4

    def read_receipts(token):
        latencies = []
        while not stop.is_set():
            start = time.perf_counter()
            page = fixture.api("/positions/liquidations?limit=10", token)
            assert "owner" in page
            latencies.append(1000 * (time.perf_counter() - start))
            time.sleep(.012)
        return latencies

    def trade_eth(token):
        latencies = []
        ready.wait(20)
        while not settled.is_set() or len(latencies) < 16:
            start = time.perf_counter()
            order = exchange.case.order(token, "buy", ".01", 2000, venue="perp", sym="ETH", leverage=10)
            assert order["state"] == "filled"
            latencies.append(1000 * (time.perf_counter() - start))
            time.sleep(.02)
        # Require committed ETH trades on both sides of the SOL risk transaction.
        for _ in range(after_sample_trades):
            order = exchange.case.order(token, "buy", ".01", 2000, venue="perp", sym="ETH", leverage=10)
            assert order["state"] == "filled"
        return latencies

    with ThreadPoolExecutor(24) as workers:
        readers = [workers.submit(read_receipts, token) for token in buyers + sellers]
        traders = [workers.submit(trade_eth, token) for token in unrelated_traders]
        try:
            ready.wait(20)
            time.sleep(.15)
            start = time.perf_counter()
            exchange.mark(114)
            settled.set()
            observed = time.perf_counter() - start
            trade_times = [delay for future in traders for delay in future.result()]
        finally:
            settled.set()
            stop.set()
        read_times = [delay for future in readers for delay in future.result()]

    audit = fixture.api("/insurance/audit", exchange.admin)
    gap = book_quantity * 2 + residual * 4
    paid = min(capital, gap)
    assert audit["mismatches"] == 0, audit
    assert Decimal(audit["covered"]) == paid and Decimal(audit["uncovered"]) == (gap - paid if baseline else 0), audit
    if not baseline:
        assert Decimal(audit["adlAbsorbed"]) == residual * 4 and audit["adlExecutions"] > 0, audit
    assert audit["receipts"] == lots + 1 and audit["bookExecutions"] == expected_fills, audit
    latency, slices, interleaved = check_book_and_wallets(fixture.db, book_quantity, paid, baseline, maker_ids)
    exchange.case.tearDown()
    return {
        "lots": 1 if single else lots,
        "cancelledOpeningOrders": len(maker_ids),
        "bookSOL": str(book_quantity),
        "privateReads": len(read_times),
        "parallelFills": len(trade_times) + after_sample_trades * len(unrelated_traders),
        "timedFills": len(trade_times),
        "entries": audit["receipts"],
        "coveredUSDT": audit["covered"],
        "uncoveredUSDT": audit["uncovered"],
        "adlAbsorbedUSDT": audit.get("adlAbsorbed", "0"),
        "adlExecutions": audit.get("adlExecutions", 0),
        "samplingAndSettlementSeconds": round(observed, 3),
        "sampleToLastReceiptMs": latency,
        "committedSlices": slices,
        "ethFillsBetweenFirstAndLastForcedFill": interleaved,
        "reader": {**stats(read_times), "max_ms": round(max(read_times), 2)},
        "trader": {**stats(trade_times), "max_ms": round(max(trade_times), 2)},
        "mismatches": audit["mismatches"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lots", type=int, default=384)
    parser.add_argument("--unbatched-baseline",action="store_true",
                        help="Compare a previous exchange-server from before durable risk runs")
    parser.add_argument("--single-position",action="store_true",
                        help="One large SOL position with this many equal-price makers and opening-order refunds")
    args = parser.parse_args()
    lots = args.lots
    if not 16 <= lots <= 2048 or lots % 16:
        parser.error("lots must be a multiple of 16, between 16 and 2048")
    with ExitStack() as stack:
        exchange = FundedExchange(stack, capacity=40)
        print(json.dumps(run(exchange, lots, args.unbatched_baseline, args.single_position)))


if __name__ == "__main__":
    main()
