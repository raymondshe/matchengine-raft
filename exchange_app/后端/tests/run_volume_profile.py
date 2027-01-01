"""Carry genuine chart executions from a funded C2C trade into spot, margin and a perp close."""
import argparse
from contextlib import ExitStack, closing
from decimal import Decimal
import json
from pathlib import Path
import sqlite3
import time
import uuid

import fixture
from run_account_protection import prepare
from run_device_activity import finances
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_volume_profile import origin, profile


def references(db):
    with closing(sqlite3.connect(db)) as conn:
        return conn.execute("""
            SELECT x.order_id,x.fill_seq,x.at_ms,x.precision,p.price,f.price
            FROM order_chart_executions x JOIN order_chart_origins p ON p.order_id=x.order_id
            JOIN fills f ON f.seq=x.fill_seq ORDER BY x.order_id""").fetchall()


def main(previous):
    current = fixture.BIN
    with ExitStack() as stack:
        stack.callback(setattr, fixture, "BIN", current)
        if previous:
            fixture.BIN = previous.resolve(strict=True)
        e = FundedExchange(stack)
        f, case = e.f, e.case
        merchant, _, _, buyer, escrow = prepare(e)
        since = int(time.time() * 1000) - 1000
        for px in ("1999.99", "2000.01"):
            case.order(buyer, "sell", ".02", px)
        assert case.order(merchant, "buy", ".04", "2000.01")["state"] == "filled"
        before = finances(f.db)
        f.stop()
        fixture.BIN = current
        f.start()
        assert finances(f.db) == before
        page = profile(f, since, int(time.time() * 1000))
        assert page["trades"] == 2
        last = max((b["last"] for b in page["bands"]), key=lambda p: int(p["seq"]))
        assert last["price"] == "2000.01"
        spot = origin(last)
        body = dict(kind="order", venue="spot", symbol="ETH", wallet="spot", side="buy",
                    type="limit", price=spot["price"], quantity=".004", chartPrice=spot)
        if previous:
            fixture.BIN = previous
            try:
                with second_service(f) as old:
                    old.api("/command", buyer, body, uuid.uuid4().hex, want=422)
            finally:
                fixture.BIN = current
            assert finances(f.db) == before

        assert f.api("/c2c/orders/"+escrow, buyer)["state"] == "paid"
        f.release(merchant, escrow)
        assert case.wallet(buyer) == 10
        case.move(buyer, "spot", 10)
        cash = case.wallet(buyer, "spot")
        nonce = uuid.uuid4().hex
        placed = f.api("/command", buyer, body, nonce)
        assert f.api("/command", buyer, body, nonce) == placed
        assert placed["chartPrice"] == spot and placed["state"] == "open"
        case.order(merchant, "sell", ".003", spot["price"])
        f.cmd(buyer, "cancel_order", id=placed["id"])
        def receipt(token, order_id):
            return f.api("/orders/receipt?order="+order_id, token)
        detail = receipt(buyer, placed["id"])
        assert detail["detail"]["state"] == "cancelled" and detail["detail"]["chartPrice"] == spot
        assert detail["items"][0]["seq"] != last["seq"] and detail["items"][0]["quantity"] == "0.003"
        assert case.wallet(buyer, "spot") == cash - Decimal("6.00003")
        assert case.wallet(buyer, "spot", field="held") == 0

        case.move(merchant, "margin:ETH", 20, source="spot")
        margin = case.order(merchant, "buy", ".007", spot["price"], wallet="margin", chartPrice=spot)
        case.order(buyer, "sell", ".007", spot["price"])
        margin_receipt = receipt(merchant, margin["id"])["detail"]
        assert (margin_receipt["wallet"], margin_receipt["state"], margin_receipt["chartPrice"]) == ("margin:ETH", "filled", spot)
        assert case.wallet(merchant, "margin:ETH", "ETH") == Decimal(".007")

        long, _, _ = e.trader("profile-long")
        short, _, _ = e.trader("profile-short")
        book, _, _ = e.trader("profile-close-maker")
        e.order(short, "sell", ".2", 100)
        e.order(long, "buy", ".2", 100)
        lot = f.api("/positions/risk?symbol=SOLUSDT", long)["selected"]["id"]
        perp_page = profile(f, since, int(time.time()*1000), source="venue-perp", symbol="SOLUSDT")
        assert perp_page["trades"] == 1
        perp = origin(perp_page["bands"][0]["last"], "venue-perp", "SOLUSDT")
        e.order(book, "buy", ".2", 100)
        close = case.order(long, "sell", ".2", 100, venue="perp", sym="SOL", leverage=10,
                           intent="close", contract=lot, chartPrice=perp)
        settled = receipt(long, close["id"])
        assert settled["detail"]["chartPrice"] == perp and settled["detail"]["state"] == "filled"
        settlement = settled["detail"]["closeSettlement"]
        assert settlement["complete"] and settlement["quantity"] == "0.2" and settlement["unlinked"] == "0"
        assert settled["items"][0]["seq"] != perp["execution"]["seq"]
        assert f.api("/positions/settlements/audit", e.admin)["mismatches"] == 0
        assert case.wallet(merchant, "merchant_bond", field="held") == 50
        assert case.wallet(merchant, "spot", field="held") == 190
        assert command(f, "audit-wallets")["mismatches"] == 0

        key, bundle, target = (f.path / name for name in ("recovery.key", "signed", "review"))
        recipient = command(f, "ledger-recovery-key", key)["recipient"]
        authority = command(f, "ledger-backup-authority")["authority"]
        command(f, "backup-ledger", recipient, bundle)
        restored = command(f, "restore-ledger", bundle, authority, key, target)
        copydb = target / "exchange.sqlite3"
        assert restored["state"] == "review" and restored["mismatches"] == 0
        linked = references(f.db)
        assert len(linked) == 3 and all(p == fp for *_, p, fp in linked)
        assert linked == references(copydb) and finances(f.db) == finances(copydb)
        print(json.dumps(dict(upgraded=bool(previous), restored="review", linkedOrders=len(linked),
            escrowReleasedUSDT=10, bondUSDT=50, retainedSpotReserveUSDT=190, spotSpentUSDT="6.00003",
            marginReceivedETH="0.007", closedSOL=settlement["quantity"], mismatches=0)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--upgrade-from", type=Path)
    main(parser.parse_args().upgrade_from)
