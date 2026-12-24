"""Verify historical acknowledgements and rejected late orders across a signed ledger handoff."""

import argparse
import json
import sqlite3
import subprocess
import uuid
import time
from concurrent.futures import ThreadPoolExecutor
from threading import Barrier
from contextlib import ExitStack, closing
from pathlib import Path

import fixture
from load_market import stats
from run_insurance_settlements import FundedExchange
from run_ledger_recovery import handoff
from test_trading_queue import buy


def snapshot(path):
    tables = ("wallets", "orders", "fills", "movements", "commands")
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("BEGIN")
        assert not db.execute("PRAGMA foreign_key_check").fetchall()
        return {
            t: db.execute("SELECT * FROM " + t + " ORDER BY rowid").fetchall()
            for t in tables
        }


def replay_while_writer_waits(server, user, historical):
    body, nonce, ack = historical
    clients = 24
    ready = Barrier(clients + 1)

    def replay():
        ready.wait(8)
        start = time.perf_counter()
        assert server.api("/command", user, body, nonce) == ack
        return 1000 * (time.perf_counter() - start)

    with (
        ThreadPoolExecutor(clients) as stream,
        closing(sqlite3.connect(server.db)) as db,
    ):
        db.execute("BEGIN IMMEDIATE")
        try:
            jobs = [stream.submit(replay) for _ in range(clients)]
            ready.wait(8)
            time.sleep(0.7)
            finished = sum(j.done() for j in jobs)
        finally:
            db.rollback()
        return {
            "replays": clients,
            "returnedWhileLocked": finished,
            **stats([j.result() for j in jobs]),
        }


def main(previous):
    current = fixture.BIN
    with ExitStack() as stack:
        stack.callback(setattr, fixture, "BIN", current)
        fixture.BIN = previous
        e = FundedExchange(stack)
        f = e.f

        def tool(binary, *args):
            result = subprocess.run(
                [binary, *map(str, args)],
                env=f.env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            assert result.returncode == 0, (args[0], result.stderr[-350:])
            return json.loads(result.stdout)

        user, owner, _ = e.case.user("pending-before-upgrade")
        maker, _, _ = e.case.user("old-liquidity")
        e.deposit(user, 200)
        e.case.move(user, "spot", 200)
        address = e.deposit(maker, 1)
        tx = e.node.send_asset("ETH", address, ".03")
        e.node.finalize()
        assert f.verify(maker, "ERC20", tx)["new"] == 1
        e.case.move(maker, "spot", ".03", "ETH")
        e.case.order(maker, "sell", ".01", 1800)
        historical = []
        for price in ["1800", "1790"]:
            body, nonce = buy(price), uuid.uuid4().hex
            ack = f.api("/command", user, body, nonce)
            assert f.api("/orders/receipt", user, body, nonce) == dict(
                owner=owner, item=ack
            )
            historical.append((body, nonce, ack))
        assert [r["state"] for _, _, r in historical] == ["filled", "open"]
        cancellation = dict(kind="cancel_order", id=historical[-1][2]["id"])
        nonce = uuid.uuid4().hex
        historical.append(
            (cancellation, nonce, f.api("/command", user, cancellation, nonce))
        )
        key = f.path / "recovery-key"
        recipient = tool(previous, "ledger-recovery-key", key)["recipient"]
        pin = tool(previous, "ledger-backup-authority")["authority"]
        before_change = replay_while_writer_waits(f, user, historical[0])
        before = snapshot(f.db)
        old = f.path / "old-archive"
        review = f.path / "review-copy"
        tool(previous, "backup-ledger", recipient, old)
        restored = tool(current, "restore-ledger", old, pin, key, review)
        assert restored["state"] == "review" and restored["mismatches"] == 0
        assert snapshot(review / "exchange.sqlite3") == before
        f.stop()
        fixture.BIN = current
        f.start()
        assert snapshot(f.db) == before

        def confirm_history():
            for original, operation, response in historical:
                assert f.api(
                    "/orders/requests/receipt", user, original, operation
                ) == dict(
                    owner=owner, operation=operation, status="posted", item=response
                )
                assert f.api("/command", user, original, operation) == response

        confirm_history()
        after_change = replay_while_writer_waits(f, user, historical[0])
        assert after_change["returnedWhileLocked"] == after_change["replays"]
        abandoned, operation = buy("1810"), uuid.uuid4().hex
        ended = f.api("/orders/requests/abandon", user, abandoned, operation)
        assert ended == dict(
            owner=owner, operation=operation, status="abandoned", item=None
        )
        f.api("/command", user, abandoned, operation, want=409)
        protected = snapshot(f.db)
        f.stop()
        handoff(f, key, recipient, pin)
        assert snapshot(f.db) == protected
        confirm_history()
        assert f.api("/orders/requests/receipt", user, abandoned, operation) == ended
        f.api("/command", user, abandoned, operation, want=409)
        assert snapshot(f.db) == protected
        e.case.tearDown()
        f.cli("audit-wallets")
        print(
            json.dumps(
                dict(
                    historicalAcknowledgements=len(historical),
                    historicalFills=1,
                    originalNumbersFenced=1,
                    signedRestores=2,
                    activatedRestoredLedger=True,
                    previousReplay=before_change,
                    currentReplay=after_change,
                    ledgerDifferences=0,
                )
            )
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("previous", type=Path)
    main(p.parse_args().previous.resolve())
