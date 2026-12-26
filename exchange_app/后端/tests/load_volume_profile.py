"""Read pinned price distributions while two Rust processes match privately funded SOL orders."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from decimal import Decimal
import json
from threading import Barrier
import time

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_volume_profile import profile


def main():
    writers, readers, seed_rounds, rounds = 8, 16, 260, 64
    total = writers * (seed_rounds + rounds)
    with ExitStack() as stack:
        e = FundedExchange(stack)
        f = e.f
        peer = stack.enter_context(second_service(f))
        maker = e.trader("profile-book", 30000)[0]
        clients = [e.trader("profile-trader-"+str(i))[0] for i in range(writers)]
        e.order(maker, "sell", Decimal(".1") * total, 100)
        start = int(time.time() * 1000) - 1000
        # One interval deliberately straddles the live fills throughout the run.
        end = start + 3_600_000
        def read(service, cursor=None):
            return profile(service, start, end, 48, "venue-perp", "SOLUSDT", cursor)
        def match(i, count):
            latencies = []
            for n in range(count):
                server = (f, peer)[(i+n) % 2]
                before = time.monotonic()
                placed = server.cmd(clients[i], "order", venue="perp", symbol="SOL", side="buy",
                                    type="limit", price="100", quantity=".1", leverage=10)
                assert placed["state"] == "filled"
                latencies.append((time.monotonic() - before) * 1000)
            return latencies
        with ThreadPoolExecutor(writers) as pool:
            list(pool.map(lambda i: match(i, seed_rounds), range(writers)))
        initial = read(f)
        assert initial["trades"] == 2048 and initial["next"]
        tail = read(peer, initial["next"])
        assert tail["trades"] == writers * seed_rounds - 2048 and tail["next"] is None
        assert tail["watermark"] == initial["watermark"]
        gate = Barrier(writers + readers)
        def add(i):
            gate.wait()
            return match(i, rounds)
        def view(i):
            gate.wait()
            pinned_ms, fresh_ms = [], []
            for j in range(8):
                service = (f, peer)[(i+j) % 2]
                before = time.monotonic()
                assert read(service, initial["next"]) == tail
                pinned_ms.append((time.monotonic()-before) * 1000)
                before = time.monotonic()
                first = read(service)
                second = read((peer, f)[(i+j) % 2], first["next"])
                fresh_ms.append((time.monotonic()-before) * 1000)
                assert second["watermark"] == first["watermark"] and second["next"] is None
                count = first["trades"] + second["trades"]
                assert writers * seed_rounds <= count <= total
                bands = first["bands"] + second["bands"]
                assert sum(Decimal(b["base"][0]) for b in bands) == Decimal(".1") * count
                assert sum(Decimal(b["quote"][0]) for b in bands) == 10 * count
                assert all(b["base"][1:] == ["0", "0"] for b in bands)
            return pinned_ms, fresh_ms
        with ThreadPoolExecutor(gate.parties) as pool:
            writing = [pool.submit(add, i) for i in range(writers)]
            reading = [pool.submit(view, i) for i in range(readers)]
            orders = [v for job in writing for v in job.result()]
            results = [job.result() for job in reading]
        first = read(peer)
        last = read(f, first["next"])
        assert first["trades"] + last["trades"] == total and last["next"] is None
        assert read(f, initial["next"]) == tail
        assert command(f, "audit-wallets")["mismatches"] == 0
        print(json.dumps(dict(processes=2, clients=gate.parties, fundedFills=total,
            fillsDuringReads=len(orders), pinnedReads=readers*8, completeSnapshots=readers*8,
            originalCount=writers*seed_rounds, finalVolumeSOL=str(Decimal(".1")*total),
            order=stats(orders), pinnedPage=stats([v for a,_ in results for v in a]),
            twoPages=stats([v for _,b in results for v in b]), mismatches=0)))


if __name__ == "__main__":
    main()
