"""Deterministic time boundaries on disposable signed account ledgers."""

import sqlite3
import time
from contextlib import closing
from decimal import Decimal as D
from urllib.parse import urlencode

from interest_time import shift_loan
from test_email_security import new_device
from test_ledger_recovery import command
from test_wallet_repay import BorrowerCase, select

PATH = "/margin/interest/days"
S = 100000000
DEN = 365 * 86400 * 100


class Days(BorrowerCase):
    def daily(self, want=200, who=None, **kw):
        return self.f.api(
            PATH
            + "?"
            + urlencode(dict({"symbol": "ETH", "asset": "USDT", "days": 7}, **kw)),
            who or self.a,
            want=want,
        )

    def db(self):
        return self.sql(
            "SELECT principal,interest,updated,carry FROM loans WHERE uid=? AND symbol='ETH' AND asset='USDT'",
            (self.uid,),
        )[0]

    def advance(self, days):
        shift_loan(self.f, self.uid, days * 86400)

    def verify(self, v):
        rows = v["rows"]
        for r in rows:
            a, b = r["open"], r["close"]
            self.assertEqual(D(a["due"]) + D(r["accrued"]) - D(r["paid"]), D(b["due"]))
            self.assertEqual(
                D(a["pending"]) + D(r["accrued"]) - D(r["booked"]), D(b["pending"])
            )
            self.assertEqual(
                D(a["principal"]) + D(r["borrowed"]) - D(r["repaid"]), D(b["principal"])
            )
        for i, j in zip(rows, rows[1:]):
            self.assertEqual(i["open"], j["close"])
            self.assertEqual(i["from"], j["until"])
        for k, x in v["totals"].items():
            self.assertEqual(D(x), sum(D(r[k]) for r in rows), k)

    def test_daily_interest_cross_midnight_partial_and_period_repayment(self):
        self.setup_loan()
        self.advance(2)
        self.f.cmd(self.a, "repay", symbol="ETH", asset="USDT", quantity="0.001")
        self.advance(1)
        self.borrow(amount="2")
        self.advance(1)
        before = self.db()
        report = self.daily()
        self.verify(report)
        self.assertEqual(before, self.db())
        self.assertEqual(report["totals"]["borrowed"], "82")
        self.assertEqual(report["totals"]["paid"], "0.001")
        self.assertEqual(report["rows"][0]["close"]["principal"], "82")
        self.assertTrue(any(D(r["booked"]) > D(r["accrued"]) for r in report["rows"]))
        t = report["scope"]["asOf"]
        p, owed, updated, carry = before
        self.assertEqual(
            D(report["rows"][0]["close"]["due"]) * S,
            owed + (p * 6 * (t - updated) + carry) // DEN,
        )
        last = self.post(self.plan([select(amount="interest")], ["funding"]))["items"][
            0
        ]
        self.daily(422, focus=report["rows"][0]["date"], snapshot=report["snapshot"])
        after = self.daily()
        self.verify(after)
        day = self.daily(focus=after["rows"][0]["date"], snapshot=after["snapshot"])
        self.assertEqual(day["items"][-1]["id"], last["repayment"])
        self.assertEqual(day["items"][-1]["paid"], last["interest"])
        self.assertEqual(day["items"][-1]["balance"]["principal"], "82")
        self.assertEqual(day["items"][-1]["balance"]["due"], "0")
        self.assertEqual(day["items"][-1]["balance"]["pending"], "0")
        self.audit(1, 1)

    def test_boundaries_in_utc_and_beijing_no_rounding_per_day(self):
        self.setup_loan()
        start = (int(time.time()) // 86400 - 4) * 86400 + 16 * 3600
        shift_loan(self.f, self.uid, self.db()[2] - start)
        for zone, first in [("Beijing", 86400), ("UTC", 28800)]:
            page = self.daily(zone=zone)
            self.verify(page)
            row = next(x for x in page["rows"] if x["count"])
            self.assertEqual(row["seconds"], first)
            self.assertEqual(D(row["accrued"]) * S, 80 * S * 6 * first // DEN)
            self.assertEqual(row["close"]["carry"], 80 * S * 6 * first % DEN)
            self.assertEqual(row["booked"], "0")
            self.assertEqual(
                D(page["totals"]["accrued"]) * S,
                80 * S * 6 * (page["scope"]["asOf"] - start) // DEN,
            )
            day = self.daily(zone=zone, end=row["date"], days=1)
            self.assertEqual(day["rows"], [row])
        self.f.cmd(self.a, "repay", symbol="ETH", asset="USDT", repayAll=True)
        newer = self.daily()
        self.verify(newer)
        self.assertEqual(newer["totals"]["accrued"], newer["totals"]["paid"])
        self.assertEqual(
            newer["rows"][0]["close"],
            dict(principal="0", pending="0", carry=0, due="0"),
        )
        self.borrow(amount="10")
        self.verify(self.daily())
        self.audit(0, 0)

    def test_read_scope_freeze_and_invalid_snapshots(self):
        self.setup_loan()
        self.f.api(PATH, want=401)
        self.daily(403, uid=self.uid)
        self.daily(403, who=self.agent, scope="platform", uid=self.uid)
        self.daily(403, scope="platform", uid=self.uid)
        self.daily(403, who=self.admin)
        self.daily(422, who=self.admin, scope="platform", uid="unknown")
        res = self.daily()
        self.verify(res)
        key = {"snapshot": res["snapshot"], "focus": res["rows"][0]["date"]}
        for kw in [
            dict(days=0),
            dict(days=91),
            dict(end="2026-02-29"),
            dict(end="2099-12-31"),
            dict(zone="local"),
            dict(asset="SOL"),
            dict(symbol="INVALID"),
            dict(unrelated="1"),
            dict(after=1),
            dict(focus=key["focus"]),
            dict(snapshot=key["snapshot"]),
        ]:
            self.daily(422, **kw)
        for extra in [
            {"days": 30},
            {"zone": "UTC"},
            {"who": self.b},
            {"asset": "ETH"},
            {"who": self.admin, "scope": "platform", "uid": self.uid},
            {"after": 123456},
            {"focus": "2009-01-04"},
            {"snapshot": key["snapshot"] + "a"},
        ]:
            self.daily(422, **(key | extra))
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="只读核对",
        )
        self.assertEqual(self.daily(**key)["items"][0]["action"], "borrow")
        self.assertEqual(
            self.daily(who=self.admin, scope="platform", uid=self.uid)["totals"][
                "borrowed"
            ],
            "80",
        )
        self.assertEqual(self.daily(who=self.b)["totals"]["borrowed"], "0")

    def test_device_switch_invalidates_existing_calendar_proof(self):
        self.setup_loan()
        page = self.daily()
        key = dict(focus=page["rows"][0]["date"], snapshot=page["snapshot"])
        self.assertEqual(self.daily(**key)["items"][0]["action"], "borrow")
        next_device = new_device()
        proof = self.f.email_proof("device", self.credentials, next_device)
        current = self.f.api(
            "/login", data=self.credentials | proof, device=next_device
        )["token"]
        self.daily(401)
        route = PATH + "?" + urlencode(dict(symbol="ETH", asset="USDT", days=7))
        self.f.api(route + "&" + urlencode(key), current, want=422, device=next_device)
        fresh = self.f.api(route, current, device=next_device)
        self.assertNotEqual(fresh["snapshot"], key["snapshot"])
        self.assertEqual(fresh["totals"]["borrowed"], "80")

    def test_missing_event_clock_cannot_hide_a_settled_borrow_and_repayment(self):
        self.move(self.a, "margin:ETH", 120)
        self.borrow(amount="5")
        self.f.cmd(self.a, "repay", symbol="ETH", asset="USDT", repayAll=True)
        self.borrow(amount="60")
        self.assertEqual(self.daily()["totals"]["count"], 3)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("BEGIN IMMEDIATE")
            ddl = db.execute(
                "SELECT sql FROM sqlite_schema WHERE name='margin_clock_retain'"
            ).fetchone()[0]
            db.execute("DROP TRIGGER margin_clock_retain")
            db.execute(
                "DELETE FROM margin_interest_clocks WHERE event<(SELECT MAX(event) FROM margin_interest_clocks)"
            )
            db.execute(ddl)
        self.daily(422)
        self.assertEqual(
            self.f.api("/margin/reconciliation", self.admin)["interestClocks"], 1
        )
        command(self.f, "audit-isolated-margin", ok=False)

    def test_event_pages_pinned_under_multiple_loans(self):
        self.move(self.a, "margin:ETH", 120)
        for _ in range(22):
            self.borrow(amount="1")
        self.advance(1)
        z = "UTC" if 120 < int(time.time()) % 86400 < 86280 else "Beijing"
        r = self.daily(zone=z)
        q = dict(focus=r["rows"][1]["date"], snapshot=r["snapshot"], zone=z)
        a = self.daily(**q)
        self.assertEqual(len(a["items"]), 20)
        b = self.daily(after=a["next"], **q)
        self.assertIsNone(b["next"])
        events = a["items"] + b["items"]
        self.assertEqual(len(set(row["id"] for row in events)), 22)
        self.assertEqual(
            [int(i["seq"]) for i in events], sorted(int(i["seq"]) for i in events)
        )
        self.assertEqual(b["rows"][0]["close"]["principal"], "22")
        self.assertEqual(
            sum(D(i["accrued"]) for i in events) + D(b["rows"][0]["tail"]["accrued"]),
            D(r["rows"][1]["accrued"]),
        )
        self.daily(422, **(q | dict(focus=r["rows"][0]["date"], after=a["next"])))
        self.borrow(amount="2")
        self.daily(422, **q)

    def test_original_coin_precision_and_calendar_leap_day(self):
        self.move(self.a, "margin:ETH", 120)
        self.f.cmd(self.admin, "sandbox_trade_assets")
        self.f.cmd(self.admin, "fund_pool", asset="ETH", quantity="0.0001")
        self.borrow("ETH", "ETH", "0.0001")
        shift_loan(self.f, self.uid, 75 * 86400, asset="ETH")
        r = self.daily(days=90, asset="ETH")
        self.verify(r)
        self.assertEqual(r["totals"]["borrowed"], "0.0001")
        self.assertGreater(D(r["totals"]["accrued"]), 0)
        self.assertEqual(self.daily()["totals"]["borrowed"], "0")
        p = self.daily(end="2024-03-01", days=3)
        self.assertEqual(
            [i["date"] for i in p["rows"]], ["2024-03-01", "2024-02-29", "2024-02-28"]
        )
        self.audit(0, 0)

    def test_loan_and_clock_are_atomic_with_checked_carry(self):
        self.setup_loan()
        self.advance(1)
        saved = self.db()
        self.sql(
            "CREATE TRIGGER blocked_clock BEFORE INSERT ON margin_interest_clocks BEGIN SELECT RAISE(ABORT,'fixture'); END"
        )
        self.f.cmd(self.a, "borrow", symbol="ETH", quantity="1", want=500)
        self.sql("DROP TRIGGER blocked_clock")
        self.assertEqual(saved, self.db())
        self.assertEqual(self.daily()["totals"]["count"], 1)
        self.borrow(amount="1")
        self.audit(0, 0)
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("UPDATE margin_interest_clocks SET carry=carry+1")
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("DELETE FROM margin_interest_clocks")
        self.sql("UPDATE loans SET carry=(carry+1)%3153600000 WHERE uid=?", (self.uid,))
        self.daily(422)
        audit = self.f.api("/margin/reconciliation", self.admin)
        self.assertIn("interest_clock", {x["check"] for x in audit["issues"]})
        command(self.f, "audit-isolated-margin", ok=False)
