"""Amend a partially filled historical list, then settle it after an encrypted ledger handoff."""

import argparse
import os
import sqlite3
import subprocess
import uuid
from contextlib import closing
from pathlib import Path
from unittest.mock import patch


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys
    from test_spot_order_lists import ListFixture, pending
    from test_c2c_incoming import second_service
    from test_ledger_recovery import command

    case = ListFixture()
    try:
        with patch.object(fixture, "BIN", previous):
            case.setUp()
            f = case.f
            initial = case.body(pending("fixed"))
            nonce = uuid.uuid4().hex
            ack = case.submit(initial, nonce)
            order = ack["id"]
            case.order(case.b, "sell", ".04", 2000)
            scope = dict(wallet="spot", symbol="ETH", side="buy", category="orders")
            old_quote = f.api("/orders/cancel-all/quote", case.a, scope)
            f.stop()
        f.start()
        raw = case.item(order)
        assert raw["specified"] == "0.1"

        def reduce(leg, size):
            return dict(
                kind="reduce_spot_list",
                id=order,
                leg=leg,
                remaining=size,
                expected=case.item(order)["reductionTerms"],
            )

        pending_key = uuid.uuid4().hex
        pending_body = reduce("pending", ".04")
        first = case.submit(pending_body, pending_key)
        with patch.object(fixture, "BIN", previous), second_service(f) as old:
            last = dict(
                kind="order",
                side="sell",
                quantity=".06",
                price="2000",
                symbol="ETH",
                venue="spot",
                type="limit",
            )
            old.api("/command", case.b, last, uuid.uuid4().hex, want=500)
            assert case.item(order)["working"]["remaining"] == "0.06"
            old.cmd(
                case.a,
                "cancel_all_orders",
                authorization=old_quote["authorization"],
                want=500,
            )
            assert case.item(order)["state"] == "waiting"
            old.cmd(
                case.b,
                "order",
                side="sell",
                quantity=".01",
                price="2000",
                symbol="ETH",
                venue="spot",
                type="limit",
            )
        resized = case.submit(reduce("working", ".025"))
        assert resized["released"] == "50"
        terms = case.item(order)["reductionTerms"]
        assert terms["filled"] == "0.05" and terms["pendingQuantity"] == "0.04"
        # Never synthesize historical authorizations when restoring a damaged copy.
        for label, missing, reason in [
            ("part", ["spot_list_cancel_approvals"], "凭证结构不完整"),
            ("all", ["spot_list_reductions", "spot_list_cancel_approvals"], "缺少记录"),
        ]:
            clone = f.path / (label + "-cut.sqlite3")
            with (
                closing(sqlite3.connect(f.db)) as src,
                closing(sqlite3.connect(clone)) as dst,
            ):
                src.backup(dst)
                for table in missing:
                    dst.execute("DROP TABLE " + table)
                dst.commit()
            checked = subprocess.run(
                [current, "serve"],
                env={
                    **f.env,
                    "EXCHANGE_DB": str(clone),
                    "EXCHANGE_BIND": "127.0.0.1:0",
                },
                capture_output=True,
                text=True,
                timeout=15,
            )
            assert checked.returncode and reason in checked.stderr, (
                label,
                checked.stderr[-220:],
            )
        clone = f.path / "missing-accepted-row.sqlite3"
        with (
            closing(sqlite3.connect(f.db)) as src,
            closing(sqlite3.connect(clone)) as dst,
        ):
            src.backup(dst)
            dst.execute(
                "DELETE FROM spot_list_reductions WHERE seq=?", (first["revision"],)
            )
            dst.commit()
        checked = subprocess.run(
            [current, "serve"],
            env={**f.env, "EXCHANGE_DB": str(clone), "EXCHANGE_BIND": "127.0.0.1:0"},
            capture_output=True,
            text=True,
            timeout=15,
        )
        assert checked.returncode and "与现存数量凭证不符" in checked.stderr
        key, recipient, pin = keys(f)
        f.stop()
        handoff(f, key, recipient, pin)
        assert (
            case.submit(initial, nonce) == ack
            and case.submit(pending_body, pending_key) == first
        )
        assert case.item(order)["reductionTerms"] == terms
        case.order(case.b, "sell", ".025", 2000)
        q = case.item(order)
        assert (q["working"]["quantity"], q["originalSpecified"], q["actual"]) == (
            "0.075",
            "0.1",
            "0.04",
        )
        case.order(case.c, "buy", ".05", 1890)
        case.order(case.b, "sell", ".01", 1890)
        assert case.item(order)["child"]["filled"] == "0.04"
        assert (
            len(f.api("/spot/order-lists/" + order + "/reductions", case.a)["items"])
            == 2
        )
        for domain in (
            "audit-spot-lists",
            "audit-cancel-orders",
            "audit-wallets",
            "audit-spot-settlements",
            "audit-trade-fees",
        ):
            assert command(f, domain)["mismatches"] == 0
        print(
            "A pre-upgrade list retained two amended legs, prior FIFO, and both signed receipts across recovery. Older writer safely handled a partial fill; stale final fill and batch cancellation rolled back. Actual stop sold 0.04 ETH."
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("previous", type=Path)
    p.add_argument("current", type=Path)
    args = p.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
