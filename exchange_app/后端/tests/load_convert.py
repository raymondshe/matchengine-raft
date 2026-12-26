"""Mixed read/write traffic across two Rust nodes sharing a genuine private-chain funded ledger."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
import argparse
import json
import sqlite3
from threading import Barrier
import time
import uuid

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_convert import PAIR
from test_ledger_recovery import command


def main(traders, readers, rounds):
    with ExitStack() as stack:
        exchange = FundedExchange(stack, capacity=traders + 4)
        f, c = exchange.f, exchange.case
        pool_address = exchange.deposit(exchange.admin, 1)
        tx = exchange.node.send_asset(
            "ETH", pool_address, str(traders * rounds // 2000 + 1)
        )
        exchange.node.finalize()
        f.verify(exchange.admin, "ERC20", tx)
        f.cmd(
            exchange.admin,
            "convert_inventory",
            asset="ETH",
            direction="add",
            quantity=str(traders * rounds // 2000 + 1),
        )
        users = []
        for i in range(traders):
            t, _, _ = c.user("convert-load-" + str(i))
            exchange.deposit(t, rounds + 20)
            users.append(t)
        peer = stack.enter_context(second_service(f))
        gate = Barrier(traders + readers + 1)

        def trade(i):
            gate.wait()
            samples = []
            quotes = []
            client = users[i]
            for j in range(rounds):
                primary, other = (f, peer) if (i + j) % 2 else (peer, f)
                start = time.perf_counter()
                q = primary.api(
                    "/convert/quote", client, dict(pair=PAIR, amount="1", unit="from")
                )
                quotes.append((time.perf_counter() - start) * 1000)
                nonce = uuid.uuid4().hex
                fields = dict(quote=q["id"], proof=q["proof"])
                start = time.perf_counter()
                ack = other.cmd(client, "convert_accept", nonce=nonce, **fields)
                samples.append((time.perf_counter() - start) * 1000)
                assert ack["pay"] == "1" and ack["receive"] == "0.0004995"
                if j % 8 == 0:
                    assert (
                        primary.cmd(client, "convert_accept", nonce=nonce, **fields)
                        == ack
                    )
            return samples, quotes

        def view(i):
            gate.wait()
            latencies = []
            for j in range(rounds * 2):
                token = users[i % traders]
                node = f if (j + i) % 2 else peer
                start = time.perf_counter()
                rows = node.api("/convert/history?limit=10", token)
                assert len(rows["items"]) <= 10 and all(
                    row["owner"] == rows["owner"] for row in rows["items"]
                )
                latencies.append((time.perf_counter() - start) * 1000)
            return latencies

        with ThreadPoolExecutor(traders + readers) as workers:
            trades = [workers.submit(trade, i) for i in range(traders)]
            views = [workers.submit(view, i) for i in range(readers)]
            gate.wait()
            start = time.perf_counter()
            data = [job.result() for job in trades]
            elapsed = time.perf_counter() - start
            reads = [t for job in views for t in job.result()]
        expected = traders * rounds
        report = command(f, "audit-convert")
        assert (
            report["mismatches"] == 0
            and report["fills"] == report["events"] == expected
        )
        assert c.wallet(exchange.admin, "convert_inventory", "USDT") == expected
        assert all(
            c.wallet(t) == 20
            and c.wallet(t, "spot", "ETH") == Decimal("0.0004995") * rounds
            for t in users
        )
        with closing(sqlite3.connect(f.db)) as db:
            actual = db.execute(
                "SELECT COUNT(*) FROM movements WHERE reason IN('闪兑支付','闪兑到账','闪兑库存收入','闪兑库存支出')"
            ).fetchone()[0]
            assert actual == 4 * expected
        assert command(f, "audit-wallets")["mismatches"] == 0
        c.tearDown()
        print(
            json.dumps(
                dict(
                    traders=traders,
                    readers=readers,
                    services=2,
                    fills=expected,
                    postings=actual,
                    seconds=round(elapsed, 2),
                    fillsPerSecond=round(expected / elapsed, 2),
                    execution=stats([n for a, _ in data for n in a]),
                    quote=stats([n for _, a in data for n in a]),
                    history=stats(reads),
                    duplicateFills=0,
                    mismatches=0,
                )
            ),
            flush=True,
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--traders", type=int, default=24)
    p.add_argument("--readers", type=int, default=12)
    p.add_argument("--rounds", type=int, default=32)
    opts = p.parse_args()
    if not (
        1 <= opts.traders <= 96 and 1 <= opts.readers <= 96 and 1 <= opts.rounds <= 2048
    ):
        p.error("Choose 1–96 traders and readers, and 1–2048 rounds.")
    main(opts.traders, opts.readers, opts.rounds)
