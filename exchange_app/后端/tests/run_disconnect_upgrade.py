"""Pre-guard open orders, old-writer cutoff and signed backup recovery in isolation."""

import argparse
import os
import time
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_disconnect import Disconnect
    from test_ledger_recovery import command

    c = Disconnect()
    try:
        with patch.object(fixture, "BIN", previous):
            c.setUp()
            f = c.f
            oid = c.order(c.a, "sell", ".2", 2000)["id"]
            later = c.order(c.a, "sell", ".1", 2100)["id"]
            c.order(c.b, "buy", ".05", 2000)
            card = f.cmd(
                c.a,
                "ticket",
                receipt=dict(type="order", id=oid),
                body="核对升级前的挂单",
            )
            path = "/tickets/" + card["id"] + "/messages"
            original = f.api(path, c.a)["caseReceipt"]["initial"]
            f.stop()
        assert c.sql(
            "SELECT count(*) FROM sqlite_schema WHERE name='disconnect_guards'"
        ) == [(0,)]
        assert command(f, "audit-cancel-orders")["mismatches"] == 0
        assert command(f, "audit-support")["mismatches"] == 0
        f.start()
        assert c.get()["items"] == []
        assert c.order_state(oid)["remaining"] == "0.15"
        assert f.api(path, c.a)["caseReceipt"]["initial"] == original
        arm = c.arm([oid])
        gid = arm["id"]
        receipt = f.cmd(
            c.a, "ticket", receipt=dict(type="disconnect", id=gid), body="核对保护申请"
        )
        proof = "/tickets/" + receipt["id"] + "/messages"
        before = f.api(proof, c.a)["caseReceipt"]["initial"]
        recovery = keys(f)
        f.stop()
        time.sleep(max(0, arm["deadlineMs"] / 1000 - time.time() + 0.1))
        # Binary predating the feature cannot post a late fill, even when no
        # current worker is alive. The trigger must revert the entire match.
        with patch.object(fixture, "BIN", previous):
            f.start()
            try:
                c.order(c.b, "buy", ".02", 2000, want=500)
            finally:
                f.stop()
        assert c.sql("SELECT state,remaining FROM orders WHERE id=?", (oid,)) == [
            ("open", 15000000)
        ]
        assert c.sql("SELECT count(*) FROM fills") == [(1,)]
        handoff(f, *recovery)
        c.wait_for(lambda: c.show(gid)["state"] == "fired")
        d = c.show(gid)
        assert d["orders"][0]["result"]["released"] == "0.15"
        assert c.order_state(later)["state"] == "open"
        assert f.api(path, c.a)["caseReceipt"]["initial"] == original
        assert f.api(proof, c.a)["caseReceipt"]["initial"] == before
        c.check(cancelled=1)
        c.tearDown()
        print(
            "Legacy fill rolled back. Handoff closed only the expired remainder. Tickets and balances retained."
        )
    finally:
        c.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
