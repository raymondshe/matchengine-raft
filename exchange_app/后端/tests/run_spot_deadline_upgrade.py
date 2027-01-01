"""Upgrade an ordinary signed book, fence the old executable and restore timed orders."""

import os
import subprocess
import sys
import time
from pathlib import Path
from unittest.mock import patch


def main():
    previous, current = (Path(x).resolve(strict=True) for x in sys.argv[1:])
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_spot_deadlines import SpotDeadlines, terms

    t = SpotDeadlines()
    try:
        with patch.object(fixture, "BIN", previous):
            t.setUpClass()
            t.setUp()
            f = t.f
            a = t.spot()
            m, _ = t.trader(1000)
            old = t.order(a, "buy", ".1", 1900)["id"]
            ticket = f.cmd(
                a, "ticket", receipt={"type": "order", "id": old}, body="核对本次挂单"
            )["id"]
            thread = "/tickets/" + ticket + "/messages"
            proof = f.api(thread, a)["caseReceipt"]["initial"]
            balance = t.me(a)["wallets"]
            initial = t.rows("PRAGMA application_id")[0][0]
            assert not initial & 128
            f.stop()
        f.start()
        assert t.rows("PRAGMA application_id") == [(initial | 128,)]
        assert t.me(a)["wallets"] == balance
        assert f.api(thread, a)["caseReceipt"]["initial"] == proof
        assert t.current(a, old)["time_in_force"] == "GTC"
        legacy = subprocess.run(
            [previous, "audit-wallets"],
            env={**f.env, "EXCHANGE_DB": str(f.db)},
            capture_output=True,
            timeout=30,
        )
        assert legacy.returncode != 0 and "未知的账本环境" in legacy.stderr.decode(), (
            legacy.stderr[-160:]
        )
        end = terms()
        order = t.order(a, "sell", ".2", 2100, **end)["id"]
        replacement = t.edit(a, t.current(a, order), ".15", 2110)["id"]
        loan = t.trade(m, "sell", ".1", 2140, maxBorrow=".1", **end)["id"]
        t.earlier([loan], (int(time.time()) + 1) * 1000)
        expired = t.expired(m, loan)
        assert expired["repaid"] == "0.1"
        t.check()
        current_balances = t.me(a)["wallets"]
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert t.me(a)["wallets"] == current_balances
        assert t.current(a, replacement)["good_till_ms"] == end["goodTillDate"]
        assert t.expired(m, loan) == expired
        assert f.api(thread, a)["caseReceipt"]["initial"] == proof
        t.earlier([order, replacement], (int(time.time()) + 1) * 1000)
        assert t.expired(a, replacement)["released"] == "0.15"
        assert t.wallet(a, "spot", "ETH") == 1
        assert t.wallet(a, "spot", "USDT", "held") == 190
        assert t.current(a, old)["state"] == "open"
        t.check()
        t.tearDown()
        print(
            "Old order and support evidence preserved, old version fenced, signed handoff, loan and replacement expiry verified."
        )
    finally:
        t.doClassCleanups()


if __name__ == "__main__":
    main()
