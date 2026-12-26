"""Preserve a real old subscription, customer case and wallet through upgrade and signed restore."""

import argparse
import os
from decimal import Decimal as D
from pathlib import Path
from unittest.mock import patch


def run(old, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_earn import deposit
    from test_ledger_recovery import command
    from test_reinvest import Roll

    case = Roll()
    try:
        with patch.object(fixture, "BIN", old):
            case.setUp()
            f, t = case.f, case.a
            case.key = case.launch(bps=876)
            r = f.cmd(t, "earn_subscribe", **deposit(case.key, "500"))
            ticket = f.cmd(
                t, "ticket", receipt={"type": "earn", "id": r["id"]}, body="核对原申购"
            )["id"]
            path = "/tickets/" + ticket + "/messages"
            card = f.api(path, t)["caseReceipt"]
            before = case.me(t)["wallets"]
            f.stop()
        assert command(f, "audit-wallets")["mismatches"] == 0
        f.start()
        assert case.view()["roll"]["state"] == "off"
        assert case.me(t)["wallets"] == before
        assert f.api(path, t)["caseReceipt"] == card
        assert f.api("/earn/history?id=" + r["id"], t)["items"] == [r]
        rule = case.grant("1")
        manual = case.manual()
        payment = f.api("/command", t, manual, "reinvest-lab-manual-00001")
        assert payment["roll"]["reason"] == "manual"
        linked = f.cmd(
            t,
            "ticket",
            receipt={"type": "earn", "id": payment["id"]},
            body="核对本次复投",
        )["id"]
        second = "/tickets/" + linked + "/messages"
        snap = f.api(second, t)["caseReceipt"]
        assert snap["initial"]["roll"] == payment["roll"]
        assert case.view()["roll"]["id"] == rule["id"]
        case.check()
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert f.api(path, t)["caseReceipt"] == card
        assert f.api(second, t)["caseReceipt"] == snap
        assert f.api("/command", t, manual, "reinvest-lab-manual-00001") == payment
        assert case.view()["roll"]["id"] == rule["id"]
        value = case.view()["position"]["principal"]
        assert D(value) == 500 + D(payment["roll"]["amount"])
        f.cmd(t, "earn_redeem", product=case.key, account="spot", amount=value)
        assert case.view()["roll"]["state"] == "ended"
        assert case.wallet(t, "spot") == 500 + D(case.view()["position"]["paid"])
        case.check()
        print(
            "Prior subscription, scoped receipts, reinvestment and signed handoff verified"
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("previous", type=Path)
    p.add_argument("current", type=Path)
    q = p.parse_args()
    run(q.previous.resolve(strict=True), q.current.resolve(strict=True))
