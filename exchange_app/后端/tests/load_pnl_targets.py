"""Exercise one shared ticker, many independent close batches, and two local writers."""

import time
import uuid
from concurrent.futures import ThreadPoolExecutor

from test_c2c_incoming import second_service
from test_pnl_targets import ROOT, Targets


def run():
    x = Targets()
    try:
        x.setUp()
        f = x.f
        users = []
        for n in range(16):
            a, uid, _ = x.account("observer" + str(n))
            x.limit(a, "SOL", "buy", ".5", 100)
            assert x.limit(x.peer, "SOL", "sell", ".5", 100)["state"] == "filled"
            x.limit(a, "ETH", "buy", ".01", 1900)
            users.append((a, uid))
        x.limit(x.maker, "SOL", "buy", "8", 99)
        with second_service(f) as peer, ThreadPoolExecutor(10) as pool:
            requests = []
            for a, _ in users:
                body = x.plan(token=a, profit="1", loss=None)
                nonce = uuid.uuid4().hex
                for server in f, peer:
                    requests.append((server, a, body, nonce))

            def create(job):
                server, a, body, key = job
                for i in range(8):
                    r = server.api("/command", a, body, key, want=(200, 429, 503))
                    if r.get("id"):
                        return r
                    time.sleep(0.08 * (i + 1))
                raise AssertionError("command not confirmed")

            receipts = list(pool.map(create, requests))
            assert receipts[::2] == receipts[1::2] and len(
                {r["id"] for r in receipts}
            ) == len(users)
            assert x.sql("SELECT count(*) FROM pnl_watch") == [(16,)]
            # A burst crosses the 96-event page boundary, immediately reverts,
            # and precedes subsequent quotes for all sixteen accounts.
            time.sleep(0.18)
            start = time.monotonic()
            x.tick(*([("SOL", 101)] * 99 + [("SOL", 102), ("SOL", 100)]))
            x.wait_for(
                lambda: (
                    x.sql("SELECT count(*) FROM close_batches WHERE state='done'")
                    == [(16,)]
                ),
                45,
            )
            print(
                "16 distinct batches finished after a 101 tick burst in",
                round(time.monotonic() - start, 3),
                "s",
            )
            assert x.sql("SELECT count(*) FROM pnl_watch") == [(0,)]
            x.wait_for(lambda: x.sql("SELECT count(*) FROM pnl_ticks") == [(0,)])
            for (a, uid), receipt in zip(users, receipts[::2], strict=True):
                data = peer.api(ROOT, a)
                assert data["owner"] == uid and data["status"]["lots"] == 0
                (row,) = data["items"]
                assert (
                    row["id"] == receipt["id"]
                    and row["state"] == "profit"
                    and row["trigger"]["total"] == "1"
                )
                assert (
                    row["residual"] == 0
                    and row["orders"] == 1
                    and row["release"] == "3.8"
                )
                assert str(x.wallet(a, "futures")) == "799.5"
            x.verify(16, 16)
            f.cli("audit-perp-closes")
            print(
                "32 submissions, 16 owners, 16 triggers. Cancellations, releases, actual fills and balances matched exactly."
            )
    finally:
        x.doCleanups()


if __name__ == "__main__":
    run()
