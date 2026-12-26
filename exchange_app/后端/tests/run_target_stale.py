"""Wall-clock freshness across a service outage on a temporary ledger."""

import time

from test_pnl_targets import Targets


def run():
    case = Targets()
    try:
        case.setUp()
        f = case.f
        case.lot("buy", "SOL", "1", 100)
        case.limit(case.maker, "SOL", "buy", "1", 99)
        case.sql("""CREATE TRIGGER hold_decision BEFORE INSERT ON close_batches
            BEGIN SELECT RAISE(ABORT,'test pause before commitment'); END""")
        target = case.arm()
        case.tick(("SOL", 104))
        case.wait_for(
            lambda: (
                case.sql("SELECT turn_ms FROM pnl_watch WHERE plan=?", (target,))[0][0]
                > 0
            )
        )
        f.stop()
        case.sql("DROP TRIGGER hold_decision")
        assert case.sql("SELECT count(*) FROM close_batches") == [(0,)]
        old = case.sql(
            "SELECT max(observed) FROM pnl_ticks WHERE symbol='SOL' AND price=10400000000"
        )[0][0]
        assert old is not None
        print(
            "Uncommitted crossing queued. Waiting for the actual 90 second freshness window.",
            flush=True,
        )
        time.sleep(max(0, (old + 90400) / 1000 - time.time()))
        f.start()
        case.wait_for(lambda: case.read()["status"]["mark"] is not None, 30)
        case.wait_for(
            lambda: (
                case.sql("SELECT count(*) FROM pnl_ticks WHERE observed<=?", (old,))
                == [(0,)]
            )
        )
        r = case.read()["status"]
        assert r["active"] == target and r["mark"]["total"] == "0"
        assert r["contract"] is None and r["missingContract"] == ["SOL"]
        assert case.sql("SELECT COUNT(*) FROM close_batches") == [(0,)]
        f.perp_prices["SOL"] = 104
        f.index_prices["SOL"] = 104
        row, detail = case.result(target)
        assert row["trigger"]["items"][0]["atMs"] > old + 90000
        assert row["trigger"]["total"] == "4" and detail["totals"][0]["filled"] == "1"
        assert case.wallet(case.owner, "futures") == 799
        case.verify()
        print(
            "Stale crossing ignored, missing last trade exposed, fresh crossing filled once at 99 and balance matched."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    run()
