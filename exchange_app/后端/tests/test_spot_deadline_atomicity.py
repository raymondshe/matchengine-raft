"""Failure injection on a disposable database only. No production clock controls."""

import sqlite3
import time
import unittest
from contextlib import closing

import test_spot_deadlines as book


class ExpiryRecovery(unittest.TestCase):
    def test_missing_proof_rolls_back_credit_and_restart_releases_once(self):
        t = book.SpotDeadlines()
        self.addCleanup(t.doClassCleanups)
        t.setUpClass()
        t.setUp()
        a, _ = t.trader(1000)
        oid = t.trade(a, "sell", ".1", 2100, maxBorrow=".1", **book.terms())["id"]

        def position():
            return t.rows(
                """select state,reserve,borrow_reserve,active,expired_ms,
              (select held from wallets where uid=o.uid and wallet=o.wallet and asset='ETH'),
              coalesce((select principal from loans where uid=o.uid and symbol='ETH' and asset='ETH'),0),
              (select count(*) from movements where ref=o.id and reason='现货限价委托按时到期'),
              (select count(*) from margin_loan_events where order_id=o.id and source='gtd')
              from orders o join order_deadlines d on d.order_id=o.id where o.id=?""",
                oid,
            )

        with closing(sqlite3.connect(t.f.db)) as db, db:
            db.execute("""CREATE TRIGGER fail_expiry BEFORE INSERT ON spot_deadline_releases
              BEGIN SELECT RAISE(ABORT,'fixture: journal unavailable');END""")
        t.earlier([oid], int(time.time()) * 1000)
        # A synchronous owner write must attempt to settle before doing anything else.
        t.f.cmd(a, "cancel_order", id=oid, want=500)
        self.assertEqual(
            position(),
            [("open", 10000000, 10000000, 1, None, 10000000, 10000000, 0, 0)],
        )
        t.f.stop()
        with closing(sqlite3.connect(t.f.db)) as db, db:
            db.execute("DROP TRIGGER fail_expiry")
        t.f.start()
        done = t.expired(a, oid)
        self.assertEqual(done["repaid"], "0.1")
        expected = [("expired", 0, 0, 0, done["atMs"], 0, 0, 1, 1)]
        self.assertEqual(position(), expected)
        t.f.stop()
        t.f.start()
        self.assertEqual(position(), expected)
        t.check()
        t.tearDown()
