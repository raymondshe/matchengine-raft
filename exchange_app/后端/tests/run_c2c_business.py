"""Private-chain deposits, rolling Rust upgrade, old order fencing and signed ledger recovery."""

from argparse import ArgumentParser
from contextlib import ExitStack, closing
from pathlib import Path
import sqlite3
from unittest.mock import patch

from run_insurance_settlements import FundedExchange
from test_c2c_business import ShopHours
from test_c2c_incoming import second_service
from test_c2c_offers import authorize, take
from test_ledger_recovery import command


def run(previous):
    with ExitStack() as stack:
        with (
            patch("fixture.BIN", previous.resolve()),
            patch("test_ledger_recovery.BIN", previous.resolve()),
        ):
            exchange = FundedExchange(stack, capacity=4)
            f = exchange.f
            case = ShopHours()
            case.f, case.admin = f, exchange.admin
            m, uid, _ = case.user("rolling-store")
            b, _, _ = case.user("rolling-taker")
            exchange.deposit(m, 190)
            f.cmd(m, "merchant_apply")
            f.cmd(
                case.admin,
                "merchant_review",
                target=uid,
                decision="approved",
                required="100",
                reason="隔离链营业升级",
            )
            f.cmd(m, "merchant_pledge", quantity="100")
            ad = case.ad(m, "7", stock="60", rails=("bank", "wechat", "alipay"))
            old = f.cmd(b, "p2p_order", ad=ad, quantity="2", channel="bank")["id"]
            f.cmd(b, "p2p_step", id=old, step="paid", payerReference="OLD-TEST")
            legacy_quote = authorize(f, b, ad)
            legacy = stack.enter_context(second_service(f))
            key, old_backup = f.path / "restore-key", f.path / "old-backup"
            recipient = command(f, "ledger-recovery-key", key)["recipient"]
            authority = command(f, "ledger-backup-authority")["authority"]
            command(f, "backup-ledger", recipient, old_backup)
        f.stop()
        f.start()

        def restore(bundle, label, count):
            dest = f.path / label
            result = command(f, "restore-ledger", bundle, authority, key, dest)
            assert (result["state"], result["mismatches"]) == ("review", 0)
            db = dest / "exchange.sqlite3"
            stats = command(f, "audit-c2c", db=db)["summary"]
            assert (
                stats["businessEvents"],
                stats["businessDifferences"],
                stats["mismatches"],
            ) == (count, 0, 0)
            assert command(f, "audit-wallets", db=db)["mismatches"] == 0
            return db

        restore(old_backup, "history", 0)
        compatible = take(f, b, legacy_quote)["id"]
        f.cmd(b, "p2p_step", id=compatible, step="cancel")
        stale = authorize(legacy, b, ad)
        pause = case.change(m, "break", "0")["id"]
        assert legacy.api("/c2c/market?owner=" + uid)["items"] == []
        legacy.cmd(b, "p2p_order", ad=ad, quantity="2", channel="bank", want=(422, 500))
        rev = case.change(m, "resume", pause)["id"]
        take(f, b, stale, want=409)
        legacy.cmd(b, "p2p_order", ad=ad, quantity="2", channel="bank", want=500)
        assert case.wallet(m, field="held") == 60
        live = take(f, b, authorize(f, b, ad, channel="wechat"))["id"]
        assert case.read(b, live)["businessBooking"]["revision"] == rev
        assert "businessBooking" not in case.read(b, old)
        # Keep the genuine durable job outstanding until the backup contains it.
        with closing(sqlite3.connect(f.db, timeout=10)) as db:
            db.execute(
                "CREATE TRIGGER fixture_shop_outage BEFORE INSERT ON c2c_shop_pauses BEGIN SELECT raise(ABORT,'isolated interrupted release'); END"
            )
            db.commit()
            case.change(m, "close", rev)
            middle = f.path / "closing-backup"
            command(f, "backup-ledger", recipient, middle)
            db.execute("DROP TRIGGER fixture_shop_outage")
            db.commit()
        copy = restore(middle, "in-progress", 3)
        with closing(sqlite3.connect(copy)) as db:
            assert db.execute("SELECT COUNT(*) FROM c2c_shop_jobs").fetchone() == (1,)
            assert db.execute(
                "SELECT state FROM p2p_orders WHERE id=?", (old,)
            ).fetchone() == ("paid",)
        f.stop()
        f.start()
        end = case.settled(m)
        assert end["items"][0]["releasedUSDT"] == "56"
        legacy.release(m, old)
        f.cmd(b, "p2p_step", id=live, step="cancel")
        assert (
            case.wallet(m),
            case.wallet(m, field="held"),
            case.wallet(b),
            case.wallet(m, "merchant_bond", field="held"),
        ) == (88, 0, 2, 100)
        final = f.path / "final-backup"
        command(f, "backup-ledger", recipient, final)
        restored = restore(final, "complete", 3)
        with (
            closing(sqlite3.connect(f.db)) as a,
            closing(sqlite3.connect(restored)) as z,
        ):
            for table in (
                "wallets",
                "p2p_orders",
                "c2c_shop_events",
                "c2c_shop_status",
                "c2c_shop_jobs",
                "c2c_shop_pauses",
                "c2c_shop_bookings",
                "c2c_ad_changes",
            ):
                assert sorted(map(repr, a.execute("SELECT * FROM " + table))) == sorted(
                    map(repr, z.execute("SELECT * FROM " + table))
                ), table
                assert z.execute(
                    "SELECT count(*) FROM sqlite_schema WHERE tbl_name=? AND name GLOB 'ledger_write_guard_*'",
                    (table,),
                ).fetchone() == (3,)
        print(
            "Passed private EVM transfer, old quote compatibility, obsolete-writer fencing, in-flight escrow, interrupted close, and three signed restores."
        )


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    run(parser.parse_args().previous)
