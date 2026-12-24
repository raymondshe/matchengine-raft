"""Check legacy XLAN rebates and support, upgrade and recover a funded pool on a fresh host."""

import argparse
import os
import uuid
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_launchpool import BASE, body
    from test_ledger_recovery import command
    from test_xlan_drop import Drops

    case = Drops()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            case.prepare()
            f = case.f
            owner = case.b
            history = case.page(owner)["items"]

            def consult(kind, item):
                key = f.cmd(
                    owner,
                    "ticket",
                    receipt=dict(type=kind, id=item["id"]),
                    body="核对平台币回执",
                )["id"]
                return "/tickets/" + key + "/messages"

            old = consult("xlan", history[0])
            proof = f.api(old, owner)["caseReceipt"]
            wallets = case.me(owner)["wallets"]
            f.stop()
        assert case.sql(
            "SELECT count(*) FROM sqlite_schema WHERE name='launch_pools'"
        ) == [(0,)]
        f.start()
        assert (
            f.api(old, owner)["caseReceipt"] == proof
            and case.me(owner)["wallets"] == wallets
        )
        assert case.page(owner)["items"] == history and not f.api(BASE, owner)["items"]

        def quote(t, action, **params):
            return body(f.api(BASE + "/preview", t, dict(action=action, **params)))

        funding = quote(
            case.admin, "publish", asset="USDT", budget="10", minutes=30, cap="0.01"
        )
        pool = f.api("/command", case.admin, funding, uuid.uuid4().hex)["pool"]
        stake = quote(owner, "stake", pool=pool, amount="0.01")
        key = uuid.uuid4().hex
        first = f.api("/command", owner, stake, key)
        current_path = consult("launchpool", first)
        assert (
            f.api(current_path, owner)["caseReceipt"]["current"]["lockMove"]
            == first["lockMove"]
        )
        # The full balance still earns the holding-time distribution.
        distribution = case.post(case.preview(budget="3"))
        case.wait(distribution["id"])
        assert case.records(owner)[0]["amount"] == "2"
        assert (
            case.page(owner)["locked"] == "0.01"
            and case.page(owner)["available"] == "0"
        )
        secure = keys(f)
        f.stop()
        assert command(f, "audit-wallets")["launchEvents"] == 2
        handoff(f, *secure)
        assert f.api("/command", owner, stake, key) == first
        assert f.api(BASE + "/resolve", owner, stake, key)["item"] == first
        assert f.api(old, owner)["caseReceipt"] == proof
        assert f.api(current_path, owner)["caseReceipt"]["current"]["amount"] == "0.01"
        assert case.page(owner)["items"] == history
        assert f.api(BASE, owner)["locked"] == "0.01"
        redeem = quote(owner, "redeem", pool=pool, amount="0.003")
        assert f.api("/command", owner, redeem, uuid.uuid4().hex)["position"] == "0.007"
        assert case.page(owner)["available"] == "0.003"
        assert f.api("/staff/ledger/audit", case.admin)["launchEvents"] == 3
        case.audit(2)
        print(
            "Existing balances, tickets, XLAN earnings, locked airdrop, sealed host handoff, original receipt and partial redemption passed."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
