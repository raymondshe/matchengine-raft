"""Verify an old signed archive and a new receipt-preserving restore on isolated ledgers."""

import json
import sqlite3
import subprocess
from argparse import ArgumentParser
from contextlib import closing
from pathlib import Path

import fixture
from test_c2c_ads import AdHelpers
from test_c2c_offers import authorize, take


def main(previous):
    current = fixture.BIN
    case = AdHelpers()

    def snapshot(db):
        tables = (
            "p2p_orders",
            "movements",
            "wallets",
            "ads",
            "c2c_order_events",
            "c2c_operations",
            "c2c_express_orders",
            "c2c_ad_editions",
        )
        with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as c:
            c.execute("BEGIN")
            assert not c.execute("PRAGMA foreign_key_check").fetchall()
            return {
                table: c.execute("SELECT * FROM " + table + " ORDER BY 1,2").fetchall()
                for table in tables
            }

    try:
        fixture.BIN = previous
        case.setUp()
        f = case.f
        m, _ = case.merchant("upgrade-merchant")
        b, _, _ = case.user("upgrade-buyer")
        ad = case.ad(m, "7", rails=("bank", "alipay"))
        legacy = f.cmd(b, "p2p_order", ad=ad, quantity="2", channel="bank")["id"]
        f.cmd(b, "p2p_step", id=legacy, step="paid", payerReference="legacy-transfer")
        fast = case.place(b, case.preview(b, qty="2", rail="alipay"))["id"]
        fast_terms = case.read(b, fast)["express"]

        def run(binary, *args, db=None):
            p = subprocess.run(
                [binary, *map(str, args)],
                env={**f.env, "EXCHANGE_DB": str(db or f.db)},
                capture_output=True,
                text=True,
                timeout=60,
            )
            assert p.returncode == 0, (args[0], p.stderr[-300:])
            return json.loads(p.stdout)

        def restore(label):
            dest = f.path / (label + "-review")
            result = run(current, "restore-ledger", f.path / label, pin, key, dest)
            assert result["state"] == "review" and result["mismatches"] == 0
            return dest / "exchange.sqlite3"

        f.cmd(b, "p2p_step", id=fast, step="cancel")
        old_quote = case.preview(b, qty="2", rail="alipay")
        before = snapshot(f.db)
        key = f.path / "recovery-key"
        recipient = run(previous, "ledger-recovery-key", key)["recipient"]
        pin = run(previous, "ledger-backup-authority")["authority"]
        run(previous, "backup-ledger", recipient, f.path / "old")
        old = restore("old")
        assert snapshot(old) == before
        old_audit = run(current, "audit-c2c", db=old)["summary"]
        assert old_audit["mismatches"] == 0 and old_audit["selectedOfferOrders"] == 0
        f.stop()
        fixture.BIN = current
        f.start()
        assert snapshot(f.db) == before
        assert (
            "offerQuote" not in case.read(b, legacy)
            and case.read(b, fast)["express"] == fast_terms
        )
        # Old quick quotes remain verifiable on the same device after the executable is replaced.
        upgraded_fast = case.place(b, old_quote)["id"]
        case.f.release(m, legacy)
        q = authorize(f, b, ad, amount="14.01", unit="CNY")
        ack = take(f, b, q)
        receipt = case.read(b, ack["id"])["offerQuote"]
        assert receipt == ack["offerQuote"] and "offerQuote" not in case.read(
            b, upgraded_fast
        )
        run(current, "backup-ledger", recipient, f.path / "new")
        new = restore("new")
        summary = run(current, "audit-c2c", db=new)["summary"]
        assert (
            summary["selectedOfferDifferences"] == summary["mismatches"] == 0
            and summary["selectedOfferOrders"] == 1
        )
        assert snapshot(new) == snapshot(f.db)
        with closing(sqlite3.connect(new.as_uri() + "?mode=ro", uri=True)) as d:
            assert d.execute(
                "SELECT COUNT(*) FROM sqlite_schema WHERE tbl_name='c2c_offer_receipts' AND name GLOB 'ledger_write_guard_*'"
            ).fetchone() == (3,)
            assert d.execute("SELECT quote_id FROM c2c_offer_receipts").fetchall() == [
                (q["id"],)
            ]
        f.stop()
        f.start()
        assert case.read(b, ack["id"])["offerQuote"] == receipt
        case.tearDown()
        print(
            json.dumps(
                dict(
                    historicalOrders=2,
                    preservedQuickQuotes=1,
                    acceptedSelectedReceipts=1,
                    signedRestores=2,
                    reviewWriteGuards=3,
                    ledgerDifferences=0,
                )
            )
        )
    finally:
        case.doCleanups()
        fixture.BIN = current


if __name__ == "__main__":
    p = ArgumentParser()
    p.add_argument("previous", type=Path)
    main(p.parse_args().previous.resolve())
