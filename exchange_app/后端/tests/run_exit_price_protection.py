"""Private-EVM funded C2C purchase, protected close across an upgrade, and signed ledger recovery."""

from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch
import json
import sqlite3
import sys
import time
import uuid

import fixture
from run_convert import fund_customer
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def resume_protected_clearing(e, previous):
    f, c = e.f, e.case
    long, uid, _ = e.trader("分批保护多仓", 250)
    short, _, _ = e.trader("分批保护空仓", 250)

    def eth(t, side, size):
        return c.order(t, side, str(size), 2000, sym="ETH", venue="perp", leverage=3)

    eth(long, "buy", ".13")
    for _ in range(26):
        eth(short, "sell", ".005")

    def sql(query, args=()):
        with closing(sqlite3.connect(f.db)) as db, db:
            return db.execute(query, args).fetchall()

    lots = sql(
        "SELECT id FROM contracts WHERE symbol='ETH' AND buyer=? ORDER BY rowid", (uid,)
    )
    assert len(lots) == 26
    for (lot,) in lots:
        f.cmd(
            long,
            "position_exit",
            contract=lot,
            symbol="ETH",
            workingType="mark",
            sizeMode="all",
            strategy="protectedFixed",
            priceProtect=True,
            ruleRevision="0",
            takeProfit=dict(trigger="2005", execution="limit", price="2100"),
        )
    # Hold the second clearing slice at its commit. Earlier orders and the durable queue remain visible.
    sql(
        "CREATE TRIGGER fixture_wait_for_restart BEFORE UPDATE OF stage,slices ON perp_risk_runs WHEN OLD.symbol='ETH' AND OLD.slices>=1 BEGIN SELECT RAISE(ABORT,'waiting for clearing restart'); END"
    )
    f.prices["ETH"] = 2010
    pending = "SELECT seq FROM perp_risk_runs WHERE symbol='ETH' AND stage!='done' AND slices=1"
    children = (
        "SELECT count(*) FROM exit_plans WHERE symbol='ETH' AND order_id IS NOT NULL"
    )
    c.wait_for(lambda: bool(sql(pending)), 35)
    assert sql(children) == [(24,)]
    f.stop()
    sql("DROP TRIGGER fixture_wait_for_restart")
    if previous:
        with patch.object(fixture, "BIN", previous):
            f.start()
            try:
                time.sleep(0.75)
                assert sql(pending) and sql(children) == [(24,)]
            finally:
                f.stop()
    f.start()
    c.wait_for(lambda: sql(children) == [(26,)] and not sql(pending), 30)
    assert sql(
        "SELECT count(DISTINCT matched) FROM exit_spread_levels WHERE symbol='ETH'"
    ) == [(1,)]
    assert sql("SELECT count(*) FROM exit_spread_intake") == [(0,)]
    assert command(f, "audit-exit-coverage")["mismatches"] == 0


def run(previous=None):
    current = fixture.BIN
    with ExitStack() as stack:
        with patch.object(fixture, "BIN", previous or current):
            e = FundedExchange(stack, capacity=8)
            f, c = e.f, e.case
            holder, uid, _ = fund_customer(e)
            c.move(holder, "futures", 50)
            short, _, _ = e.trader("原合约卖方", 150)
            maker, _, _ = e.trader("买方深度", 150)
            taker, _, _ = e.trader("合约成交方", 150)
            e.order(holder, "buy", 1, 100)
            e.order(short, "sell", 1, 100)
            cid = f.api("/positions/risk?symbol=SOLUSDT", holder)["selected"]["id"]
            plain = dict(
                kind="position_exit",
                contract=cid,
                symbol="SOL",
                sizeMode="all",
                workingType="mark",
                takeProfit=dict(trigger="104", execution="limit", price="105"),
                stopLoss=dict(trigger="94", execution="market"),
            )
            old = f.api("/command", holder, plain, uuid.uuid4().hex)["id"]
            body = dict(
                plain,
                strategy="protectedFixed",
                priceProtect=True,
                ruleRevision="0",
                followPosition=True,
                replace=old,
                expectedLatest=old,
            )
            if previous:
                f.api("/command", holder, body, uuid.uuid4().hex, want=422)
            f.stop()
        f.start()
        before = f.api("/positions/exits?id=" + old, holder)["items"][0]
        assert before["state"] == "armed" and before.get("exitProtection") is None
        nonce = uuid.uuid4().hex
        receipt = f.api("/command", holder, body, nonce)
        oid = receipt["id"]

        def plan():
            return f.api("/positions/exits?id=" + oid, holder)["items"][0]

        e.mark(106)
        (first,) = plan()["exitProtection"]["samples"]
        assert not first["qualified"] and plan()["order"] is None
        archive = f.path / "held-archive"
        key = f.path / "key"
        pin = command(f, "ledger-backup-authority")["authority"]
        recipient = command(f, "ledger-recovery-key", key)["recipient"]
        command(f, "backup-ledger", recipient, archive)
        assert (
            command(f, "restore-ledger", archive, pin, key, f.path / "held-copy")[
                "mismatches"
            ]
            == 0
        )
        held_copy = f.path / "held-copy" / "exchange.sqlite3"
        assert command(f, "audit-exit-coverage", db=held_copy)["mismatches"] == 0
        with closing(sqlite3.connect(held_copy)) as db:
            assert db.execute(
                "SELECT COUNT(*) FROM exit_spread_levels WHERE held IS NOT NULL AND matched IS NULL"
            ).fetchone() == (1,)

        e.order(maker, "buy", ".2", 105)
        incoming = dict(
            kind="order",
            symbol="SOL",
            venue="perp",
            side="sell",
            quantity=".2",
            price="105",
            type="limit",
            leverage=10,
        )
        crossed = uuid.uuid4().hex
        if previous:
            with patch.object(fixture, "BIN", previous), second_service(f) as legacy:
                old_wallet = c.wallet(taker, "futures")
                legacy.api("/command", taker, incoming, crossed, want=(422, 503, 500))
                assert (
                    c.wallet(taker, "futures") == old_wallet and plan()["order"] is None
                )
                with closing(sqlite3.connect(f.db)) as db:
                    assert db.execute(
                        "SELECT count(*) FROM fills WHERE symbol='SOL'"
                    ).fetchone() == (1,)
        executed = f.api("/command", taker, incoming, crossed)
        assert (
            executed["filled"] == "0.2"
            and f.api("/command", taker, incoming, crossed) == executed
        )
        fired = plan()
        assert fired["observedPrice"] == "106" and fired["observedSeq"] is None
        assert fired["exitProtection"]["samples"][0] == first
        pair = fired["exitProtection"]["samples"][1]
        assert (pair["qualified"], pair["source"], pair["tradePrice"]) == (
            True,
            "contract",
            "105",
        )
        assert fired["order"]["remaining"] == "1"
        e.order(maker, "buy", ".4", 105)
        assert plan()["order"]["filled"] == "0.4"
        f.cmd(holder, "cancel_order", id=fired["order"]["id"])
        assert (
            f.api("/positions/risk?symbol=SOLUSDT&selected=" + cid, holder)["selected"][
                "closeable"
            ]
            == "0.6"
        )
        assert f.api("/command", holder, body, nonce) == receipt
        c.wait_for(
            lambda: c.wallet(holder, "futures")
            + c.wallet(holder, "futures", field="held")
            == Decimal("52")
        )
        report = command(f, "audit-exit-coverage")
        assert report["priceProtectionDifferences"] == report["mismatches"] == 0
        archive = f.path / "settled-archive"
        command(f, "backup-ledger", recipient, archive)
        assert (
            command(f, "restore-ledger", archive, pin, key, f.path / "settled-copy")[
                "mismatches"
            ]
            == 0
        )
        copy = f.path / "settled-copy" / "exchange.sqlite3"
        assert command(f, "audit-exit-coverage", db=copy) == report
        with closing(sqlite3.connect(f.db)) as a, closing(sqlite3.connect(copy)) as b:
            for table in [
                "exit_spread_terms",
                "exit_spread_levels",
                "exit_spread_samples",
                "exit_spread_intake",
                "exit_plans",
                "orders",
                "fills",
                "contracts",
                "wallets",
                "movements",
            ]:
                query = "SELECT * FROM " + table + " ORDER BY rowid"
                assert a.execute(query).fetchall() == b.execute(query).fetchall(), table
        resume_protected_clearing(e, previous)
        c.tearDown()
        print(
            json.dumps(
                dict(
                    legacy=bool(previous),
                    held=first["tradePrice"],
                    released=pair["tradePrice"],
                    filled="0.4",
                    stillOpen="0.6",
                    walletTotal="52",
                    signedArchives=2,
                    resumedClearingOrders=26,
                    differences=0,
                )
            )
        )


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else None)
