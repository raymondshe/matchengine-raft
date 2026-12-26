"""Reconcile daily holdings with a signed, paginated journal during live local fills."""

import json
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from decimal import Decimal as D
from threading import Barrier, Event, Lock
from urllib.parse import urlencode

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_balance_days import ROOT, ROWS


def run():
    writers, readers, count = 12, 4, 40
    n = writers * count
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=writers + 2)
        f, case = e.f, e.case
        maker, uid, _ = e.trader("balance-maker", 2 * n)
        takers = [
            e.trader("balance-taker-" + str(i), 2 * count)[0] for i in range(writers)
        ]
        f.cmd(
            e.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=200,
            takerPpm=500,
            expected="0",
        )
        case.wait_for(
            lambda: (f.api("/market?venue=perp&symbol=SOL")["mark"] or {}).get("fresh")
        )
        order = e.order(maker, "sell", D(".1") * n, 100)["id"]
        zone = "UTC" if 600 < time.time() % 86400 < 85800 else "UTC+8"
        gate, started, lock = Barrier(writers + readers), Event(), Lock()
        done = 0

        def query(t):
            q = {"asset": "USDT", "zone": zone, "wallet": "futures"}
            if t == e.admin:
                q.update(scope="platform", uid=uid)
            return q

        def check(t):
            at = time.monotonic()
            r = f.api(ROOT + "?" + urlencode({**query(t), "period": "90d"}), t)
            ms = (time.monotonic() - at) * 1000
            assert r["owner"] == uid and len(r["items"]) == 90
            d = r["items"][-1]
            total = D(d["balance"]["total"])
            k = (D(2 * n) - total) / D(".002")
            assert k == int(k) and 0 <= k <= n
            assert total == D(d["balance"]["free"]) + D(d["balance"]["held"])
            assert d["delta"] == d["balance"]
            return int(k), d, ms

        def journal(t, d, full=True):
            opts = {**query(t), "day": d["day"], "snapshot": d["snapshot"], "limit": 80}
            seqs = []
            actual_free = actual_held = D(0)
            while True:
                r = f.api(ROWS + "?" + urlencode(opts), t)
                assert r["snapshot"] == d["snapshot"] and r["owner"] == uid
                for x in r["items"]:
                    seqs.append(int(x["seq"]))
                    actual_free += D(x["free_delta"])
                    actual_held += D(x["held_delta"])
                if not r["next"] or not full:
                    break
                opts["before"] = r["next"]
            assert seqs == sorted(set(seqs), reverse=True)
            if full:
                assert len(seqs) == d["count"]
                assert D(d["balance"]["free"]) == actual_free
                assert D(d["balance"]["held"]) == actual_held
            return seqs

        def writer(t):
            nonlocal done
            gate.wait()
            for i in range(count):
                args = {
                    "venue": "perp",
                    "sym": "SOL",
                    "leverage": 10,
                    "timeInForce": "IOC",
                    "nonce": uuid.uuid4().hex,
                }
                trade = case.order(t, "buy", ".1", 100, **args)
                assert trade["state"] == "filled"
                if i % 16 == 0:
                    assert case.order(t, "buy", ".1", 100, **args) == trade
                with lock:
                    done += 1
                    if done >= 40:
                        started.set()

        def reader(i):
            t = e.admin if i % 2 else maker
            gate.wait()
            assert started.wait(50)
            k, d, _ = check(t)
            early = journal(t, d, False)
            times = []
            for _ in range(12):
                q, current, ms = check(t)
                times.append(ms)
                assert q >= k
                k = q
                journal(t, current, False)
            return t, d, early, times

        with ThreadPoolExecutor(readers + writers) as pool:
            jobs = [pool.submit(writer, t) for t in takers]
            samples = [pool.submit(reader, i) for i in range(readers)]
            for j in jobs:
                j.result()
            readings = [s.result() for s in samples]
        qty, final, _ = check(maker)
        assert qty == n
        assert all(d["count"] < final["count"] for _, d, _, _ in readings)
        for t, d, early, _ in readings:
            assert journal(t, d)[:80] == early
        assert journal(maker, final) == journal(e.admin, check(e.admin)[1])
        book = f.api("/wallets/portfolio", maker)
        assert book["reconciled"] and D(book["total"]["net"]) == D(
            final["balance"]["total"]
        )
        assert next(x for x in book["items"] if x["wallet"] == "futures")["locks"] == n
        assert (
            f.api("/orders/receipt?order=" + order, maker)["detail"]["state"]
            == "filled"
        )
        audit = f.api("/fees/audit", e.admin)
        assert (audit["entries"], audit["mismatches"]) == (2 * n, 0)
        f.cli("audit-wallets")
        case.tearDown()
        print(
            json.dumps(
                {
                    "fills": n,
                    "retries": writers * 3,
                    "readers": readers,
                    "writers": writers,
                    "entries": final["count"],
                    "balance": final["balance"],
                    "pinned": [x[1]["count"] for x in readings],
                    "dailyReads": stats([t for x in readings for t in x[3]]),
                }
            )
        )


if __name__ == "__main__":
    run()
