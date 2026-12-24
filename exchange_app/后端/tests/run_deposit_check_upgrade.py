"""Retain original receipts through schema upgrade, signed handoff and verification."""

import os
import sys
from pathlib import Path
from unittest.mock import patch


def main():
    previous, current = (Path(x).resolve(strict=True) for x in sys.argv[1:])
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_c2c_express import ExpressCase
    from test_deposit_checks import lookup

    t = ExpressCase()
    try:
        with patch.object(fixture, "BIN", previous):
            t.setUpClass()
            t.setUp()
            f = t.f
            a, _, _ = t.user("inquiry-prev")
            raw, tx = t.credit(a, 3)
            old = {"type": "deposit", "id": tx, "network": "ERC20", "index": 3}
            ticket = f.cmd(a, "ticket", receipt=old, body="原始充值回执")["id"]
            path = "/tickets/" + ticket + "/messages"
            proof = f.api(path, a)["caseReceipt"]
            assert proof["current"]["amount"] == "3"
            f.stop()
        f.start()
        assert t.wallet(a) == 3
        assert f.api(path, a)["caseReceipt"] == proof
        txid = f.transfer_event("ERC20", raw, 7)
        pending = f.cmd(a, "ticket", receipt=lookup(txid), body="请核对另一笔充值")[
            "id"
        ]
        room = "/tickets/" + pending + "/messages"
        before = f.api(room, a)["caseReceipt"]
        assert before["current"]["state"] == "unmatched"
        f.cli("audit-support")
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert f.api(path, a)["caseReceipt"] == proof
        assert f.api(room, a)["caseReceipt"] == before
        assert f.verify(a, "ERC20", txid)["new"] == 1
        assert f.verify(a, "ERC20", txid)["new"] == 0
        assert t.wallet(a) == 10
        current = f.api(room, a)["caseReceipt"]
        assert (
            current["initial"] == before["initial"]
            and current["current"]["amount"] == "7"
        )
        f.cli("audit-support")
        f.cli("audit-wallets")
        t.tearDown()
        print(
            "Upgrade, preserved ticket, restored signed inquiry, owner-only credit and idempotent retry passed."
        )
    finally:
        t.doCleanups()
        t.doClassCleanups()


if __name__ == "__main__":
    main()
