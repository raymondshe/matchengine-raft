"""Shift a disposable QA loan and all of its saved intervals by the same duration."""

import sqlite3
import tempfile
from contextlib import closing
from pathlib import Path


def shift_loan(f, uid, seconds, symbol="ETH", asset="USDT"):
    if not seconds:
        return
    path = Path(f.db).resolve(strict=True)
    if (
        path.parent.parent != Path(tempfile.gettempdir()).resolve()
        or not path.parent.name.startswith("exchange-qa-")
        or path.name != "exchange.sqlite3"
    ):
        raise ValueError("requires a disposable fixture.Instance database")
    params = (seconds, uid, symbol, asset)
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("BEGIN IMMEDIATE")
        assert (
            db.execute(
                "UPDATE loans SET updated=updated-? WHERE uid=? AND symbol=? AND asset=?",
                params,
            ).rowcount
            == 1
        )
        # Old binaries only had loans.updated. Keep all relative timings intact on
        # a new fixture instead of inventing unexplained interest at repayment.
        rule = db.execute(
            "SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='margin_clock_keep'"
        ).fetchone()
        if rule:
            db.execute("DROP TRIGGER margin_clock_keep")
            assert (
                db.execute(
                    "UPDATE margin_interest_clocks SET effective=effective-? WHERE uid=? AND symbol=? AND asset=?",
                    params,
                ).rowcount
                > 0
            )
            db.execute(rule[0])
