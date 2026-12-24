"""Race the owners of the same 32 matched lots across two local writers.
Run against isolated accounts only. No external market or chain is required.
"""

from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal as D
from threading import Barrier

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_leverage_batches import BASE, intent, key


def run():
    case = ExpressCase()
    case.sandbox = True
    case.setUp()
    try:
        f = case.f
        cohort = []
        for i in range(8):
            t, uid, _ = case.user("batch-race-" + str(i))
            f.cmd(t, "sandbox_fund")
            case.move(t, "futures", 500)
            cohort.append((t, uid))
        case.wait_for(
            lambda: (f.api("/market?venue=perp&symbol=SOL")["mark"] or {}).get("fresh")
        )
        for k in range(4):
            a, b = cohort[2 * k][0], cohort[2 * k + 1][0]
            for i in range(32):
                for t, side in [(a, "buy"), (b, "sell")]:
                    case.order(
                        t, side, "0.1", 100, sym="SOL", venue="perp", leverage=10
                    )
        spec = dict(symbol="SOL", side="all", target=5, release=False, contracts=[])
        gate = Barrier(len(cohort))
        with second_service(f) as other, ThreadPoolExecutor(max_workers=8) as pool:

            def execute(i):
                origin, repeat = (f, other) if i % 2 else (other, f)
                token, owner = cohort[i]

                def preview():
                    q = origin.api(BASE + "/preview", token, spec)
                    assert (
                        len(q["terms"]["lines"]) == 32 and q["terms"]["owner"] == owner
                    )
                    return q

                q = preview()
                gate.wait(timeout=20)
                r = origin.api("/command", token, intent(q), key(q), want=(200, 422))
                lost = "lines" not in r
                if lost:
                    assert "已变化" in r.get("error", ""), r
                    assert origin.api(BASE, token)["items"] == []
                    assert case.wallet(token, "futures") == 468
                    abandoned = origin.api(
                        BASE + "/resolve",
                        token,
                        dict(id=q["terms"]["id"], owner=owner),
                        key(q),
                    )
                    assert abandoned["status"] == "abandoned"
                    q = preview()
                    r = origin.api("/command", token, intent(q), key(q))
                assert r == repeat.api("/command", token, intent(q), key(q))
                assert len(r["lines"]) == 32 and r["add"] == "32"
                assert (
                    case.wallet(token, "futures") == D(436)
                    and case.wallet(token, "futures", field="held") == 64
                )
                assert repeat.api(BASE, token)["items"] == [r]
                return lost

            results = list(pool.map(execute, range(8)))
            assert sum(results) == 4 and all(
                results[i] != results[i + 1] for i in range(0, 8, 2)
            )
        report = f.api("/staff/ledger/audit", case.admin)
        assert (
            report["leverageBatches"] == 8
            and report["leverageAdjustments"] == 256
            and report["mismatches"] == 0
        ), report.get("issues")
        f.cli("audit-wallets")
        f.cli("audit-funding")
        print(
            "128 matched pairs, 2 writers, 8 concurrent customers. 4 stale confirmations rejected with no partial debit. 8 x 32 distinct adjustments after new consent, zero differences."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    run()
