"""Check fixed exits across an upgrade and sealed ledger handoff, including retries."""

import argparse
import os
from pathlib import Path
from unittest.mock import patch
from uuid import uuid4


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_exit_targets import Targets
    from test_ledger_recovery import command
    from test_position_exits import leg

    case = Targets()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f = case.f
            legacy = dict(
                kind="position_exit",
                symbol="SOL",
                contract=case.lot,
                sizeMode="all",
                workingType="mark",
                takeProfit=leg(105),
                stopLoss=leg(95),
                followPosition=True,
            )
            old = case.send(legacy)
            existing = case.plan(old["id"])
            # An older service must reject target placement before it can touch an existing protection.
            cas = dict(replace=old["id"], expectedLatest=old["id"])
            case.send(
                legacy | cas | dict(strategy="targetFixed", triggerEstimates={}),
                want=422,
            )
            assert case.plan(old["id"]) == existing
            f.stop()
        f.start()
        assert case.plan(old["id"]) == existing
        n = uuid4().hex
        v = case.body(
            case.quote(), case.quote("stopLoss", "-1"), followPosition=True, **cas
        )
        ack = case.send(v, nonce=n)
        assert case.plan(old["id"])["state"] == "replaced"
        plan = case.plan(ack["id"])
        report = command(f, "audit-exit-coverage")
        assert report["targetPlans"] == 1 and report["mismatches"] == 0
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        assert case.send(v, nonce=n) == ack
        assert case.plan(ack["id"]) == plan
        assert command(f, "audit-exit-coverage") == report
        f.cmd(case.a, "cancel_position_exit", id=ack["id"])
        assert case.plan(ack["id"])["state"] == "cancelled"
        assert command(f, "audit-exit-coverage")["mismatches"] == 0
        print(
            "Previous fixed exit preserved. Sealed handoff restored authorization, estimate, idempotent receipt and cancellation."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
