"""Two Rust servers share a privately funded WAL. Race reduce orders, quotes and receipt pages."""

import argparse
import copy
import json
import socket
import sqlite3
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from threading import Barrier
from urllib.error import URLError

from fixture import BIN
from load_market import stats
from run_insurance_settlements import FundedExchange


def main(writers, rounds):
    size = Decimal(".1")
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=writers + 4)
        f = e.f
        peer, _, _ = e.trader("pclose-short", writers * (rounds + 2) * 2)
        maker, _, _ = e.trader("pclose-book", writers * (rounds + 2) * 2)
        open_qty = size * (rounds + 1)
        e.order(peer, "sell", str(writers * open_qty), 100)
        accounts = []
        for n in range(writers):
            t, uid, _ = e.trader("settle-" + str(n), (rounds + 2) * 2)
            e.order(t, "buy", str(open_qty), 100)
            lot = f.api("/positions/risk?symbol=SOLUSDT", t)["selected"]["id"]
            accounts.append((t, uid, lot))
        e.f.cmd(
            e.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )
        e.order(maker, "buy", str(writers * rounds * size), 101)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        other = copy.copy(f)
        other.base = "http://127.0.0.1:" + str(port)
        process = subprocess.Popen(
            [str(BIN), "serve"],
            env={**f.env, "EXCHANGE_BIND": "127.0.0.1:" + str(port)},
            stdout=subprocess.DEVNULL,
        )

        def stop():
            process.terminate()
            process.wait(timeout=8)

        stack.callback(stop)
        for _ in range(120):
            assert process.poll() is None
            try:
                if other.api("/health")["status"] == "ok":
                    break
            except URLError:
                time.sleep(0.1)
        gate = Barrier(2 * writers + 1)

        duplicates = stack.enter_context(ThreadPoolExecutor(writers))

        def second_submit(barrier, server, token, key, ticket):
            barrier.wait()
            return server.cmd(token, "order", nonce=key, **ticket)

        def work(n, writing):
            start_cash = e.case.wallet(accounts[n][0], "futures")
            t, uid, lot = accounts[n]
            gate.wait()
            times = []
            for j in range(rounds):
                server = (f, other)[(j + n) % 2]
                now = time.perf_counter()
                if writing:
                    ticket = dict(
                        venue="perp",
                        symbol="SOL",
                        type="limit",
                        side="sell",
                        intent="close",
                        contract=lot,
                        timeInForce="IOC",
                        price="100",
                        quantity="0.1",
                    )
                    key = "pclose-submission-" + str(n) + "-" + str(j)
                    alt = other if server is f else f
                    retry = None
                    if j == 0:
                        pair = Barrier(2)
                        retry = duplicates.submit(
                            second_submit, pair, alt, t, key, ticket
                        )
                        pair.wait()
                    out = server.cmd(t, "order", nonce=key, **ticket)
                    if retry is not None:
                        assert retry.result() == out
                    times.append((time.perf_counter() - now) * 1000)
                    assert out["filled"] == "0.1" and out["state"] == "filled"
                    if j % 8 == 0:
                        assert alt.cmd(t, "order", nonce=key, **ticket) == out
                        summary = alt.api("/orders/receipt?order=" + out["id"], t)[
                            "detail"
                        ]["closeSettlement"]
                        assert (
                            summary["count"] == "1"
                            and summary["walletChange"] == "1.0899"
                        )
                else:
                    if j % 2:
                        q = server.api(
                            "/positions/close-quote",
                            t,
                            dict(
                                contract=lot, quantity="0.1", price="100", type="market"
                            ),
                        )["depth"]
                        assert q["quantity"] in ("0", "0.1")
                    else:
                        p = server.api(
                            "/positions/settlements?limit=7&contract=" + lot, t
                        )
                        assert p["owner"] == uid and all(
                            i["contract"] == lot for i in p["items"]
                        )
                    times.append((time.perf_counter() - now) * 1000)
            if writing:
                assert e.case.wallet(t, "futures") - start_cash == rounds * Decimal(
                    "1.0899"
                )
            return times

        with ThreadPoolExecutor(2 * writers) as pool:
            writes = [pool.submit(work, i, True) for i in range(writers)]
            reads = [pool.submit(work, i, False) for i in range(writers)]
            gate.wait()
            started = time.monotonic()
            written = [ms for job in writes for ms in job.result()]
            elapsed = time.monotonic() - started
            read = [ms for job in reads for ms in job.result()]
        audit = f.api("/positions/settlements/audit", e.admin)
        count = writers * rounds
        assert (audit["mismatches"], audit["receipts"]) == (0, count)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT COUNT(DISTINCT return_move),COUNT(DISTINCT pnl_move) FROM perp_close_receipts"
            ).fetchone() == (count, count)
            assert db.execute("PRAGMA foreign_key_check").fetchall() == []
        for name in ("audit-perp-closes", "audit-wallets", "audit-trade-fees"):
            f.cli(name)
        e.case.tearDown()
        print(
            json.dumps(
                dict(
                    processes=2,
                    concurrent=writers * 2,
                    closes=count,
                    simultaneousRetries=writers,
                    privateReads=len(read),
                    closesPerSecond=round(count / elapsed, 1),
                    closeMs=stats(written),
                    readMs=stats(read),
                    differences=0,
                )
            )
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--writers", type=int, default=24, choices=range(1, 36))
    parser.add_argument("--rounds", type=int, default=48, choices=range(1, 241))
    args = parser.parse_args()
    main(args.writers, args.rounds)
