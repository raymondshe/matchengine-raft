"""Duplicate creates and cancels across two services on one disposable ledger."""

import time
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal as D

from test_c2c_incoming import second_service
from test_scaled import ROOT, Scaled, confirm, nonce, spec


def run():
    x = Scaled()
    try:
        x.setUp()
        f = x.f
        users = []
        for k in range(16):
            token, _, _ = x.user("scaled-load" + str(k))
            f.cmd(token, "sandbox_fund")
            x.move(token, "spot", 300)
            users.append(token)
        with second_service(f) as peer, ThreadPoolExecutor(16) as pool:

            def post(job):
                server, token, body, key = job
                for n in range(6):
                    r = server.api("/command", token, body, key, want=(200, 429, 503))
                    if r.get("id"):
                        return r
                    time.sleep((n + 1) * 0.08)
                raise AssertionError("temporary service congestion")

            def submit(tasks):
                results = list(pool.map(post, tasks))
                assert len({r["id"] for r in results}) == len(users)
                assert results[::2] == results[1::2]
                return results[::2]

            tasks = []
            for t in users:
                q = f.api(ROOT + "/preview", t, spec(parts=20, quantity="0.1", postOnly=True))
                key = nonce()
                tasks.extend((server, t, confirm(q), key) for server in (f, peer))
            batches = submit(tasks)
            assert all(r["count"] == 20 for r in batches)
            # Exhaust the top two levels at their actual resting prices for every buyer.
            filled = x.order(x.b, "sell", "0.16", 1989)
            assert filled["filled"] == "0.16"
            tasks = []
            for t, r in zip(users, batches):
                d = peer.api(ROOT + "/detail?id=" + r["id"], t)
                assert d["batch"]["open"] == 18 and d["batch"]["filled"] == "0.01"
                assert d["batch"]["execution"]["average"] == "1994.735"
                key = nonce()
                tasks.extend(
                    (server, t, {"kind": "scaled_cancel", "id": r["id"]}, key) for server in (peer, f)
                )
            stops = submit(tasks)
            assert all(r["count"] == 18 and r["quantity"] == "0.09" for r in stops)
        for t in users:
            assert x.wallet(t, "spot", "ETH") == D(".01")
            assert x.wallet(t, "spot") == D("280.05265")
            assert x.wallet(t, "spot", field="held") == 0
        assert x.wallet(x.b, "spot", "ETH") == D(".09")
        assert x.wallet(x.b, "spot") == D("619.1576")
        x.audit_all(16, 320)
        print(
            "16 buyers, 320 orders, 32 fills, 288 cancellations, 32 duplicate requests, zero wallet differences."
        )
    finally:
        x.doCleanups()


if __name__ == "__main__":
    run()
