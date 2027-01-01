"""Private EVM-funded merchant guarantees, duplicate confirmations and concurrent history reads."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from threading import Barrier
import argparse
import json
import sqlite3
import time
import uuid
from fast_guarantee_fixture import RAILS, authorize, body_for, listing, open_appeal
from c2c_load_users import enroll
from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def run(shops, writers, readers):
    with ExitStack() as stack:
        ex = FundedExchange(stack, capacity=shops*5+4)
        f, c = ex.f, ex.case
        c.admin=ex.admin
        makers=enroll(c,shops,"guarantee-maker")
        takers=[t for t,_,_ in enroll(c,shops*5,"guarantee-taker")]
        people = []
        for i in range(shops):
            merchant, uid, _ = makers[i]
            for j in range(4):ex.deposit(takers[i*5+j],20 if (i,j)==(0,0) else 10)
            ex.deposit(merchant, 160)
            f.cmd(merchant, "merchant_apply")
            f.cmd(
                ex.admin,
                "merchant_review",
                target=uid,
                required="100",
                decision="approved",
                reason="隔离压测",
            )
            f.cmd(merchant, "merchant_pledge", quantity="100")
            ads = [listing(f, merchant, side) for side in ("buy", "sell")]
            people.append((merchant, ads))
        nodes = (f, stack.enter_context(second_service(f)))

        def checkout(index):
            token, ads = people[index]
            prepared = []
            for i in range(9):
                side = "sell" if i % 2 or i == 8 else "buy"
                o, r, p = open_appeal(
                    c, token, takers[index*5+i//2], ads[int(side == "sell")], side, RAILS[i % 3], "0.1" if i == 8 else "10"
                )
                prepared.append((token, o, r, p))
            return prepared

        # Each case can normalize a photo; the service bounds simultaneous image decodes.
        with ThreadPoolExecutor(min(3, shops)) as pool:
            orders = list(pool.map(checkout, range(shops)))
        with closing(sqlite3.connect(f.db, timeout=30)) as db, db:
            db.executemany(
                "UPDATE c2c_reviews SET reply_due_ms=? WHERE seq=? AND appeal_stage='reply'",
                [(int(time.time() * 1000) - 2, r) for group in orders for _, _, r, _ in group],
            )

        def approvals(group):
            prepared = []
            for token, o, _, p in group:
                b = body_for(f, token, o, p)
                n = uuid.uuid4().hex
                prepared.append((token, n, {**b, "verification": authorize(f, token, b, n)}))
            return prepared

        with ThreadPoolExecutor(min(12, shops)) as pool:
            orders = list(pool.map(approvals, orders))
        records = [r for group in orders for r in group[:8]]
        # Reverse the replay order to exercise both in-flight and already-committed duplicates.
        tasks = records + records[::-1]
        gate = Barrier(writers + readers)

        def write(i):
            gate.wait(20)
            dur = []
            for j in range(i, len(tasks), writers):
                token, n, b = tasks[j]
                start = time.monotonic()
                h = nodes[(i + j // writers) % 2].api("/command", token, b, n)["fastGuarantee"]
                assert h["order"] == b["id"] and h["held"] == "10"
                dur.append((time.monotonic() - start) * 1000)
            return dur

        def read(i):
            gate.wait(20)
            dur = []
            for n in range(32):
                start = time.monotonic()
                page = nodes[i % 2].api("/c2c/fast?state=open&limit=10", people[(i + n) % shops][0])
                assert len(page["items"]) <= 8
                dur.append((time.monotonic() - start) * 1000)
            return dur

        with ThreadPoolExecutor(writers + readers) as pool:
            start = time.monotonic()
            wf = [pool.submit(write, i) for i in range(writers)]
            rf = [pool.submit(read, i) for i in range(readers)]
            writes = [v for task in wf for v in task.result()]
            settled = time.monotonic() - start
            reads = [v for task in rf for v in task.result()]
        for (merchant, _), group in zip(people, orders):
            token, n, b = group[8]
            f.api("/command", token, b, n, want=422)
            assert c.me(merchant)["bond"]["fastHeld"] == "80"
            assert c.wallet(merchant, "merchant_bond", field="held") == 100
            assert c.wallet(merchant) == 90
        assert sum(c.wallet(t) for t in takers)==10
        summary = command(f, "audit-c2c")["summary"]
        assert summary["fastGuarantees"] == len(records) and summary["mismatches"] == 0
        assert command(f, "audit-wallets")["mismatches"] == 0
        c.tearDown()
        print(
            json.dumps(
                dict(
                    shops=shops,
                    writers=writers,
                    readers=readers,
                    orders=len(records),
                    confirmations=len(writes),
                    reads=len(reads),
                    holdsUSDT=shops * 80,
                    rejectedAboveCap=shops,
                    settlementsPerSecond=round(len(records) / settled, 2),
                    confirmationLatency=stats(writes),
                    historyLatency=stats(reads),
                    walletDifferences=0,
                )
            )
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--shops", type=int, default=16)
    p.add_argument("--writers", type=int, default=24)
    p.add_argument("--readers", type=int, default=16)
    a = p.parse_args()
    if not (1 <= a.shops <= 80 and 1 <= a.writers <= 64 and 1 <= a.readers <= 64):
        p.error("Invalid load configuration")
    run(a.shops, a.writers, a.readers)
