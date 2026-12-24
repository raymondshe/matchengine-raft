"""Exercise a prior batch, interest-only repayment, signed restore and automatic repayment."""

import argparse
import os
import uuid
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_margin_interest import Interest
    from test_wallet_repay import BASE, body, select

    case = Interest()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f, t = case.f, case.a
            case.move(t, "margin:ETH", 100)
            order = case.order(
                t, "buy", "0.1", 1900, wallet="margin:ETH", sideEffectType="MARGIN_BUY"
            )["id"]
            case.age()
            receipt = case.post(case.plan([select(amount="0.005")]))
            ref = {"type": "wallet_repay", "id": receipt["id"]}
            old = f.cmd(t, "ticket", receipt=ref, body="确认原还款")["id"]
            path = "/tickets/" + old + "/messages"
            proof = f.api(path, t)["caseReceipt"]
            balances = case.me(t)["wallets"]
            f.stop()
        assert case.sql(
            "SELECT COUNT(*) FROM sqlite_schema WHERE name='margin_interest_clocks'"
        ) == [(0,)]
        f.start()
        assert case.me(t)["wallets"] == balances
        assert f.api(path, t)["caseReceipt"] == proof
        day_url = "/margin/interest/days?symbol=ETH&asset=USDT&days=7"
        anchor = f.api(day_url, t)
        assert len(anchor["rows"]) == 1 and anchor["rows"][0]["from"] == anchor["since"]
        assert (
            anchor["totals"]["count"] == 0
            and anchor["rows"][0]["open"]["principal"] == "90"
        )
        assert anchor["rows"][0]["open"]["due"] == case.page()["items"][0]["after"]
        case.age(secs=2 * 86400)
        old_items = case.page()["items"]
        assert old_items[0]["batch"] == receipt["id"]
        assert old_items[0]["paid"] == "0.005" and old_items[0]["after"] != "0"
        assert old_items[1]["order"] == order and old_items[1]["state"] == "borrow"
        q = case.plan([select(amount="interest")], ["funding"])
        key = uuid.uuid4().hex
        r = case.post(q, key)
        assert r["items"][0]["principalAfter"] == "90"
        assert case.wallet(t, "margin:ETH", field="held") == 190
        line = case.page()["items"][0]
        assert line["before"] == old_items[0]["after"]
        assert line["paid"] == r["items"][0]["interest"] and line["after"] == "0"
        linked = f.cmd(
            t,
            "ticket",
            receipt={"type": "margin_interest", "id": line["id"]},
            body="核对订单借款利息",
        )["id"]
        report = f.api(day_url, t)
        assert (
            report["totals"]["paid"] == line["paid"] and report["totals"]["count"] == 1
        )
        assert (
            report["rows"][0]["close"]["principal"] == "90" and len(report["rows"]) == 3
        )
        second_path = "/tickets/" + linked + "/messages"
        secure = keys(f)
        f.stop()
        handoff(f, *secure)
        restored = f.api(day_url, t)
        assert report["rows"][1:] == restored["rows"][1:]
        assert restored["since"] == report["since"]
        assert restored["totals"]["paid"] == report["totals"]["paid"]
        assert case.post(q, key) == r
        assert f.api(BASE + "/resolve", t, body(q), key)["item"] == r
        assert f.api(second_path, t)["caseReceipt"]["current"] == line
        assert f.api(path, t)["caseReceipt"] == proof
        assert case.page()["items"] == [line, *old_items]
        case.wait_for(
            lambda: (f.api("/market?venue=spot&symbol=ETH")["mark"] or {}).get("fresh")
        )
        f.cmd(t, "cancel_order", id=order)
        final_days = f.api(day_url, t)
        assert final_days["totals"]["count"] == 2
        assert (
            final_days["rows"][0]["close"]["principal"]
            == case.page()["summary"]["principal"]
        )
        latest = case.page()
        row = latest["items"][0]
        assert row["source"] == "cancel" and row["order"] == order
        assert row["paid"] == row["accrued"] and row["before"] == "0"
        assert row["amount"] == "90" and row["principalAfter"] == row["paid"], (
            row["amount"],
            row["paid"],
            row["principalAfter"],
        )
        assert Decimal(latest["summary"]["paid"]) == sum(
            Decimal(i["paid"]) for i in latest["items"]
        )
        assert row["after"] == "0"
        if row["principalAfter"] != "0":
            f.cmd(t, "repay", symbol="ETH", asset="USDT", repayAll=True)
        final = case.page()["summary"]
        assert (
            final["principal"] == final["due"] == "0"
            and final["paid"] == final["accrued"]
        )
        case.audit(2, 2)
        print(
            "Old batch, loan interest, support snapshots, signed restore, duplicate confirmation and automatic cancellation passed."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
