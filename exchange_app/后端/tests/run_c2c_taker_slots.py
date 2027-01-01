"""Fund four pre-upgrade orders, preserve escrow and attest mixed-version admission and recovery."""

from argparse import ArgumentParser
from contextlib import ExitStack, closing
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal
from time import monotonic, time
from pathlib import Path
from unittest.mock import patch
import sqlite3
from uuid import uuid4

from run_insurance_settlements import FundedExchange
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_c2c_taker_slots import slots
from test_ledger_recovery import command


def run(previous):
    with ExitStack() as stack:
        with (
            patch("fixture.BIN", previous.resolve()),
            patch("test_ledger_recovery.BIN", previous.resolve()),
        ):
            e = FundedExchange(stack, capacity=4)
            f = e.f
            case = AdHelpers()
            case.f, case.admin = f, e.admin
            m, mid, _ = case.user("old-slot-store")
            b, bid, _ = case.user("old-slot-user")
            e.deposit(m, 180)
            f.cmd(m, "merchant_apply")
            f.cmd(
                e.admin,
                "merchant_review",
                target=mid,
                decision="approved",
                required="100",
                reason="隔离托管入资",
            )
            f.cmd(m, "merchant_pledge", quantity="100")
            ad = case.ad(m, "7", stock="50", rails=("alipay", "wechat", "bank"))
            ids = [
                f.cmd(b, "p2p_order", ad=ad, quantity="2", channel=rail)["id"]
                for rail in ("alipay", "wechat", "bank", "alipay")
            ]
            for oid in ids:
                f.cmd(b, "p2p_step", id=oid, step="paid", payerReference="TEST-OLD")
            old = stack.enter_context(second_service(f))
            key = f.path / "identity"
            recipient = command(f, "ledger-recovery-key", key)["recipient"]
            pin = command(f, "ledger-backup-authority")["authority"]
            pre = f.path / "before"
            command(f, "backup-ledger", recipient, pre)
        f.stop()
        f.start()

        def restore(bundle, name, count):
            dest = f.path / name
            r = command(f, "restore-ledger", bundle, pin, key, dest)
            assert (r["state"], r["mismatches"]) == ("review", 0)
            db = dest / "exchange.sqlite3"
            s = command(f, "audit-c2c", db=db)["summary"]
            assert (
                s["takerAdmissions"],
                s["takerSlotDifferences"],
                s["mismatches"],
            ) == (count, 0, 0)
            assert command(f, "audit-wallets", db=db)["mismatches"] == 0
            return db

        restore(pre, "restored-legacy", 0)
        assert slots(f, b) == {"used": 4, "remaining": 0, "limit": 2}
        assert all("takerAdmission" not in case.read(b, oid) for oid in ids)
        assert case.wallet(m, field="held") == 50

        def attempt(service, status):
            n = uuid4().hex
            r = service.cmd(
                b,
                "p2p_order",
                ad=ad,
                quantity="1",
                channel="bank",
                nonce=n,
                want=status,
            )
            if status != 200:
                with closing(sqlite3.connect(f.db)) as db:
                    assert not db.execute(
                        "SELECT 1 FROM commands WHERE uid=? AND nonce=?", (bid, n)
                    ).fetchone()
            return r

        for i, oid in enumerate(ids[:3]):
            for service, code in [(old, 500), (f, 422)]:
                attempt(service, code)
            old.release(m, oid)
            assert slots(f, b)["used"] == 3 - i
        assert slots(f, b)["remaining"] == 1
        new = attempt(old, 200)["id"]
        assert case.read(b, new)["takerAdmission"] == {
            "limit": 2,
            "usedBefore": 1,
            "usedAfter": 2,
        }
        mid_archive = f.path / "occupied"
        command(f, "backup-ledger", recipient, mid_archive)
        restored = restore(mid_archive, "restored-occupied", 1)
        with closing(sqlite3.connect(restored)) as db:
            assert db.execute(
                "SELECT count(*) FROM c2c_open_takers WHERE uid=?", (bid,)
            ).fetchone() == (2,)
        f.stop()
        f.start()
        f.release(m, ids[-1])
        f.cmd(b, "p2p_step", id=new, step="cancel")
        assert slots(f, b)["remaining"] == 2 and case.wallet(b) == 8
        f.cmd(m, "unlist", id=ad)
        assert (
            case.wallet(m),
            case.wallet(m, field="held"),
            case.wallet(m, "merchant_bond", field="held"),
        ) == (72, 0, 100)
        final = f.path / "finished"
        command(f, "backup-ledger", recipient, final)
        restored = restore(final, "restored-final", 1)
        with (
            closing(sqlite3.connect(f.db)) as source,
            closing(sqlite3.connect(restored)) as db,
        ):
            for table in (
                "p2p_orders",
                "wallets",
                "c2c_taker_admissions",
                "c2c_taker_epoch",
                "c2c_open_takers",
            ):
                assert sorted(
                    map(repr, source.execute("SELECT * FROM " + table))
                ) == sorted(map(repr, db.execute("SELECT * FROM " + table)))
                assert db.execute(
                    "SELECT count(*) FROM sqlite_schema WHERE tbl_name=? AND name GLOB 'ledger_write_guard_*'",
                    (table,),
                ).fetchone() == (3,)
        print(
            "Verified four old paid orders, cross-version last slot, denied reservations without fund movement, recovered receipts and three signed restores."
        )


def backlog(previous):
    """Exercise an outstanding pre-limit book using real older HTTP reservations."""
    with ExitStack() as stack:
        with patch("fixture.BIN", previous.resolve()):
            e = FundedExchange(stack, capacity=4)
            f = e.f
            case = AdHelpers()
            case.f, case.admin = f, e.admin
            seller, uid, _ = case.user("backlog-maker")
            e.deposit(seller, 800)
            f.cmd(seller, "merchant_apply")
            f.cmd(
                e.admin,
                "merchant_review",
                target=uid,
                decision="approved",
                required="100",
                reason="升级前已托管广告库存",
            )
            f.cmd(seller, "merchant_pledge", quantity="100")
            rails = ("alipay", "wechat", "bank")
            ad = case.ad(seller, "7", stock="500", low=".1", high="1", rails=rails)
            buyers = [case.user("backlog-buyer-" + str(i))[0] for i in range(32)]
            fresh, _, _ = case.user("after-upgrade-buyer")

            def reserve(i):
                return f.cmd(
                    buyers[i % 32],
                    "p2p_order",
                    ad=ad,
                    quantity=".1",
                    channel=rails[i % 3],
                )["id"]

            with ThreadPoolExecutor(24) as pool:
                orders = list(pool.map(reserve, range(4096)))
            for i, order in enumerate(orders[-32:]):
                f.cmd(
                    buyers[i],
                    "p2p_step",
                    id=order,
                    step="paid",
                    payerReference="ISOLATED-PAID",
                )
        f.stop()
        f.start()
        assert all(
            slots(f, u) == {"used": 128, "limit": 2, "remaining": 0} for u in buyers
        )
        assert (
            len(f.api("/c2c/orders?state=taker_open&limit=50", buyers[0])["items"])
            == 50
        )
        f.cmd(buyers[0], "p2p_order", ad=ad, quantity=".1", channel="bank", want=422)
        modern = f.cmd(fresh, "p2p_order", ad=ad, quantity=".1", channel="bank")["id"]
        assert case.read(fresh, modern)["takerAdmission"]["usedBefore"] == 0
        assert case.wallet(seller, field="held") == 500
        f.stop()
        with closing(sqlite3.connect(f.db)) as db, db:
            deadline = int(time()) - 1
            db.execute(
                "UPDATE p2p_orders SET deadline=? WHERE state='pending' AND id<>?",
                (deadline, modern),
            )
        start = monotonic()
        f.start()
        with closing(sqlite3.connect(f.db)) as db:
            case.wait_for(
                lambda: db.execute(
                    "SELECT COUNT(*) FROM p2p_orders WHERE state='expired'"
                ).fetchone()
                == (4064,),
                seconds=75,
            )
        drained = monotonic() - start
        assert all(slots(f, u)["used"] == 1 for u in buyers)
        assert f.api("/p2p/me?c2c=paged", buyers[0])["cancellation"]["restricted"]
        with ThreadPoolExecutor(8) as pool:
            list(pool.map(lambda oid: f.release(seller, oid), orders[-32:]))
        f.cmd(fresh, "p2p_step", id=modern, step="cancel")
        assert all(
            slots(f, u)["remaining"] == 2 and case.wallet(u) == Decimal(".1")
            for u in buyers
        )
        f.cmd(seller, "unlist", id=ad)
        assert (
            case.wallet(seller),
            case.wallet(seller, field="held"),
            case.wallet(seller, "merchant_bond", field="held"),
        ) == (Decimal("696.8"), 0, 100)
        report = command(f, "audit-c2c")["summary"]
        assert (
            report["takerAdmissions"],
            report["takerSlotDifferences"],
            report["mismatches"],
        ) == (1, 0, 0)
        assert command(f, "audit-wallets")["mismatches"] == 0
        print(
            f"4096 prior HTTP reservations, 32 paid protected, 4064 deadline settlements in {drained:.2f}s, independent post-upgrade buyer and zero audit differences."
        )


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument(
        "--backlog",
        action="store_true",
        help="also upgrade and drain 4096 pre-limit reservations",
    )
    args = parser.parse_args()
    run(args.previous)
    if args.backlog:
        backlog(args.previous)
