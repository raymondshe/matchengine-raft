"""Concurrent native spot brackets, duplicate acknowledgements, private reads and independent perpetual trades."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier
import json
import sqlite3
import time
import uuid

from load_market import stats
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_spot_order_lists import pending


def main():
    owners, readers, traders, rounds = 12, 6, 6, 20
    case = ExpressCase()
    case.setUp()
    try:
        f = case.f
        users = []
        limits=f.api("/market?venue=spot&symbol=ETH")["rules"]["openOrderLimits"]["maximum"]
        per_account=min(limits["algo"],limits["lists"],limits["orders"]//3,rounds)
        assert per_account>0
        for i in range(owners):
            t, _, _ = case.user("list-volume-" + str(i))
            case.credit(t, 1200)
            case.move(t, "spot", 500)
            case.move(t, "futures", 200)
            users.append(t)
        mm, _, _ = case.user("list-liquidity")
        case.credit(mm, 400)
        case.move(mm, "futures", 400)
        case.credit(mm, 4, native=True)
        case.move(mm, "spot", 4, "ETH")
        exit_buyer, _, _ = case.user("list-exits")
        case.credit(exit_buyer, 8000)
        case.move(exit_buyer, "spot", 8000)
        case.order(
            mm, "sell", str(Decimal(".1") * traders * rounds), 100, sym="SOL", venue="perp", leverage=5
        )
        gate = Barrier(owners + readers + traders)
        samples = [[], [], []]
        trigger_times = []
        with second_service(f) as peer:

            def work(i, first, stop):
                samples = []
                gate.wait(30)
                for j in range(first,stop):
                    s = (f, peer)[(i + j) % 2]
                    at = time.perf_counter()
                    if i < owners:
                        body = dict(
                            kind="spot_order_list",
                            venue="spot",
                            wallet="spot",
                            symbol="ETH",
                            side="buy",
                            type="limit",
                            price="2000",
                            quantity=".01",
                            followUp=pending("proceeds" if (i+j)%2==0 else "net"),
                        )
                        key = uuid.uuid4().hex
                        account=users[i]
                        result = s.api("/command", account, body, key)
                        assert (
                            result["followUp"]["state"] == "armed" and result["followUp"]["actual"] == "0.01"
                        )
                        if body["followUp"]["sizing"]=="proceeds":
                            proof=result["followUp"]["proceeds"]
                            assert (proof["assigned"],proof["returned"],proof["held"])==("0.01","0","0")
                        if j % 4 == 0:
                            assert (peer if s is f else f).api("/command", account, body, key) == result
                    elif i < owners + readers:
                        user = users[(i + j) % owners]
                        page = s.api("/spot/order-lists?wallet=spot&symbol=ETH&limit=8", user)
                        assert len(page["items"]) <= 8 and all(
                            r["owner"] == page["owner"] for r in page["items"]
                        )
                    else:
                        r = s.cmd(
                            users[i - owners - readers],
                            "order",
                            venue="perp",
                            symbol="SOL",
                            type="limit",
                            side="buy",
                            quantity=".1",
                            price="100",
                            leverage=5,
                        )
                        assert r["filled"] == "0.1"
                    samples.append((time.perf_counter() - at) * 1000)
                return samples

            with ThreadPoolExecutor(owners + readers + traders) as pool:
                # Trade out of each wave before using its order slots for the next one.
                for first in range(0,rounds,per_account):
                    stop=min(rounds,first+per_account)
                    full=Decimal(".01")*owners*(stop-first)
                    case.order(mm,"sell",str(full),2000)
                    calls=[pool.submit(work,i,first,stop) for i in range(owners+readers+traders)]
                    for i,call in enumerate(calls):
                        samples[0 if i<owners else 1 if i<owners+readers else 2].extend(call.result())
                    half=full/2
                    case.order(exit_buyer,"buy",str(half),2200)
                    case.order(exit_buyer,"buy",str(half+Decimal(".01")),1890)
                    start=time.perf_counter()
                    case.order(mm,"sell",".01",1890)
                    trigger_times.append(round((time.perf_counter()-start)*1000,2))
        with closing(sqlite3.connect(f.db)) as db:
            sums = dict(
                db.execute(
                    "SELECT p.winner,count(*) FROM spot_order_lists l JOIN spot_plans p ON p.id=l.plan WHERE p.state='filled' GROUP BY p.winner"
                )
            )
            assert sums == {"takeProfit": owners * rounds // 2, "stopLoss": owners * rounds // 2}, sums
            funded=owners*rounds//2
            assert db.execute("SELECT count(*),sum(secured),sum(distributed) FROM spot_list_proceeds").fetchone()==(funded,funded*1_000_000,funded)
            assert not db.execute("PRAGMA foreign_key_check").fetchall()
        assert case.f.api("/fees/audit", case.admin)["mismatches"] == 0
        case.f.cli("audit-wallets")
        case.f.cli("audit-spot-lists")
        case.tearDown()
        print(
            json.dumps(
                dict(
                    clients=owners + readers + traders,
                    proceeds_funded=funded,
                    processes=2,
                    lists=len(samples[0]),
                    duplicate_submissions=owners * ((rounds + 3) // 4),
                    receipts=len(samples[1]),
                    perp_fills=len(samples[2]),
                    list_placement=stats(samples[0]),
                    private_reads=stats(samples[1]),
                    perp=stats(samples[2]),
                    take_fills=sums["takeProfit"],
                    stop_fills=sums["stopLoss"],
                    trigger_ms=trigger_times,
                    mismatches=0,
                )
            )
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    main()
