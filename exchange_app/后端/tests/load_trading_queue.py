"""Exercise two Rust processes sharing one funded ledger through a brief write interruption."""

import json
import sqlite3
import time
import uuid
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_trading_queue import buy


def main():
    groups, per_group, rounds = 2, 8, 16
    total = groups * per_group * rounds
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=groups * per_group + 2)
        f = e.f
        f.stop()
        f.env.update(EXCHANGE_TRADING_INFLIGHT="16", EXCHANGE_ACCOUNT_INFLIGHT="4")
        f.start()
        nodes = [f, stack.enter_context(second_service(f))]
        assert (
            len({s.api("/staff/trading-queue", e.admin)["instance"] for s in nodes})
            == groups
        )
        maker, _, _ = e.case.user("queue-depth")
        address = e.deposit(maker, 1)
        supply = Decimal(total) / 100
        tx = e.node.send_asset("ETH", address, str(supply))
        e.node.finalize()
        assert f.verify(maker, "ERC20", tx)["new"] == 1
        e.case.move(maker, "spot", supply, "ETH")
        e.case.order(maker, "sell", str(supply), 1803)
        users = []
        standing = []
        for i in range(groups * per_group):
            token, _, _ = e.case.user("queue-buyer-" + str(i))
            e.deposit(token, 1000)
            e.case.move(token, "spot", 1000)
            nonce = uuid.uuid4().hex
            ack = f.api("/command", token, buy("1700"), nonce)
            users.append(token)
            standing.append((nonce, ack))
        identifiers = [[uuid.uuid4().hex for _ in range(rounds)] for _ in users]
        order = {**buy("1803"), "timeInForce": "IOC"}

        def submit(i, j, want=200):
            return nodes[i // per_group].api(
                "/command", users[i], order, identifiers[i][j], want=want
            )

        def cancel(i):
            return nodes[i // per_group].cmd(
                users[i], "cancel_order", id=standing[i][1]["id"]
            )

        def replay(i):
            nonce, ack = standing[i]
            # Replay on the other process using the same authenticated account and command number.
            node = nodes[1 - i // per_group]
            started = time.perf_counter()
            assert node.api("/command", users[i], buy("1700"), nonce) == ack
            assert (
                node.api("/orders/requests/receipt", users[i], buy("1700"), nonce)[
                    "item"
                ]
                == ack
            )
            return 1000 * (time.perf_counter() - started)

        def counts():
            return [s.api("/staff/trading-queue", e.admin) for s in nodes]

        def wait_for_counts(n):
            deadline = time.monotonic() + 2
            while [q["inFlight"] for q in counts()] != [n, n]:
                assert time.monotonic() < deadline, "admission observation timed out"
                time.sleep(0.01)

        asynchronous = {}
        refused = []
        statuses = Counter()
        protected = {}
        with (
            ThreadPoolExecutor(48) as writers,
            ThreadPoolExecutor(24) as readers,
            closing(sqlite3.connect(f.db)) as connection,
        ):
            connection.execute("BEGIN IMMEDIATE")
            try:
                used = Counter()
                for expected, local in enumerate(
                    [0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 6, 7], 1
                ):
                    for g in range(groups):
                        i = g * per_group + local
                        j = used[i]
                        used[i] += 1
                        asynchronous[i, j] = writers.submit(submit, i, j)
                    wait_for_counts(expected)
                planned = [
                    (i, j) for i in range(len(users)) for j in range(used[i], rounds)
                ]
                # All ordinary capacity is occupied, independently on each instance.
                jobs = [
                    (i, j, readers.submit(submit, i, j, (429, 503))) for i, j in planned
                ]
                for i, j, job in jobs:
                    rejection = job.result()
                    assert (
                        rejection["code"] == "TRADE_QUEUE_BUSY"
                        and rejection["retryAfterMs"] == 1000
                    )
                    statuses[rejection["scope"]] += 1
                    refused.append((i, j))
                next_retry = time.monotonic() + 1
                assert set(statuses) == {"account", "process"}
                replay_latencies = list(
                    readers.map(replay, list(range(len(users))) * 4)
                )
                for n in range(2):
                    for g in range(groups):
                        i = g * per_group + n
                        protected[i] = writers.submit(cancel, i)
                    wait_for_counts(15 + n)
                assert all(
                    q["waitingReductions"] == 2 and q["peak"] == 16 for q in counts()
                )
                blocked_reads = [s.api("/market?venue=spot&symbol=ETH") for s in nodes]
                assert all(r["book"]["sell"] for r in blocked_reads)
            finally:
                connection.rollback()
            results = {key: job.result() for key, job in asynchronous.items()}
            assert all(job.result()["ok"] for job in protected.values())
            for i in range(len(users)):
                if i not in protected:
                    assert cancel(i)["ok"]
            time.sleep(max(0, next_retry - time.monotonic()))

            def retry_for_account(i):
                found = {}
                for account, j in refused:
                    if account == i:
                        item = submit(i, j)
                        read = nodes[1 - i // per_group].api(
                            "/orders/requests/receipt",
                            users[i],
                            order,
                            identifiers[i][j],
                        )
                        assert read["status"] == "posted" and read["item"] == item
                        found[i, j] = item
                return found

            for record in writers.map(retry_for_account, range(len(users))):
                results.update(record)
        assert len({r["id"] for r in results.values()}) == len(results) == total
        assert all(
            r["state"] == "filled" and r["filled"] == "0.01" for r in results.values()
        )
        for user in users:
            assert e.case.wallet(user, "spot") == 1000 - Decimal("18.03") * rounds
            assert e.case.wallet(user, "spot", "ETH") == Decimal(".01") * rounds
            assert e.case.wallet(user, "spot", "USDT", "held") == 0
        assert e.case.wallet(maker, "spot") == Decimal("18.03") * total
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM fills").fetchone() == (total,)
            assert db.execute(
                "SELECT COUNT(*) FROM orders WHERE state='open' OR reserve<>0"
            ).fetchone() == (0,)
            assert not db.execute("PRAGMA foreign_key_check").fetchall()
        e.case.tearDown()
        f.cli("audit-wallets")
        print(
            json.dumps(
                dict(
                    processes=groups,
                    fundedBuyers=len(users),
                    fills=total,
                    accountRefusals=statuses["account"],
                    processRefusals=statuses["process"],
                    originalNumbersRetried=len(refused),
                    protectedCancellations=len(protected),
                    committedReplaysAndReceipts=len(replay_latencies),
                    pairedReadsDuringWriteLock=stats(replay_latencies),
                    peaks=[q["peak"] for q in counts()],
                    reconciliationDifferences=0,
                )
            )
        )


if __name__ == "__main__":
    main()
