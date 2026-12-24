"""Two independent matching processes share a private test ledger. Assert FIFO at every peak."""

import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal

from test_c2c_incoming import second_service
from test_iceberg import ice
from test_ledger_recovery import command
from test_scaled import Scaled


def run():
    case = Scaled()
    try:
        case.setUp()
        f = case.f
        buyers = []
        for i in range(16):
            token, _, _ = case.user("ice-maker-" + str(i))
            f.cmd(token, "sandbox_fund")
            case.move(token, "spot", 100)
            buyers.append(token)
        with second_service(f) as peer, ThreadPoolExecutor(16) as pool:

            def post(args):
                writer, t, body, k = args
                for n in range(8):
                    ans = writer.api("/command", t, body, k, want=(200, 429, 503))
                    if ans.get("id") or ans.get("ok"):
                        return ans
                    time.sleep(0.05 * (n + 1))
                raise AssertionError("order was not accepted")

            def paired(bodies):
                jobs = []
                for t, body in zip(buyers, bodies, strict=True):
                    k = uuid.uuid4().hex
                    jobs.extend((w, t, body, k) for w in (f, peer))
                output = list(pool.map(post, jobs))
                assert output[::2] == output[1::2]
                return output[::2]

            before = time.monotonic()
            responses = paired(
                [ice(side="buy", quantity="0.03", icebergQty="0.003") for _ in buyers]
            )
            assert len({r["id"] for r in responses}) == len(buyers)
            url = "/depth?source=venue-spot&symbol=ETHUSDT"
            for w in (f, peer):
                assert w.api(url)["bids"] == [["2000", "0.048"]]
            trade = case.order(case.b, "sell", ".24", 2000, timeInForce="FOK")
            assert trade["filled"] == "0.24"
            # Five complete rounds. Although the working depth has the same
            # displayed size, every owner has filled exactly half the order.
            for w in (f, peer):
                assert w.api(url)["bids"] == [["2000", "0.048"]]
            with closing(sqlite3.connect(f.db)) as db:
                queue = [
                    r[0]
                    for r in db.execute(
                        "SELECT id FROM orders WHERE iceberg_qty>0 ORDER BY seq"
                    )
                ]
                actual = db.execute(
                    "SELECT buy,quantity FROM fills ORDER BY seq"
                ).fetchall()
                assert actual == [(key, 300000) for key in queue] * 5
                assert db.execute(
                    "SELECT COUNT(*) FROM iceberg_refills"
                ).fetchone() == (80,)
            report = command(f, "audit-wallets")
            assert report["icebergOrders"] == 16 and report["icebergRefills"] == 80
            for t in buyers:
                owner = peer.api("/orders/iceberg", t)["items"]
                assert (
                    len(owner) == 1
                    and owner[0]["iceberg"]["part"] == 6
                    and owner[0]["reserve"] == "30"
                )
            paired([{"kind": "cancel_order", "id": r["id"]} for r in responses])
            elapsed = time.monotonic() - before
            for w in (f, peer):
                assert w.api(url)["bids"] == []
            for t in buyers:
                assert case.wallet(t, "spot") == 70
                assert case.wallet(t, "spot", "USDT", "held") == 0
                assert case.wallet(t, "spot", "ETH") == Decimal("0.015")
            assert case.wallet(case.b, "spot") == 780
        for task in ["audit-wallets", "audit-trade-fees", "audit-order-limits"]:
            f.cli(task)
        print(
            f"16 buyers, 2 writers, 32 duplicate pairs, 80 fills, 80 replenishments, 5 FIFO rounds. Audit and all balances verified ({elapsed:.3f}s)."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    run()
