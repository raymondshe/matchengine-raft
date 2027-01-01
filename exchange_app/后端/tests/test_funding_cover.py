"""Device signed funding cover, private receipts and rollback at a real cutoff."""

import json
import os
import sqlite3
import subprocess
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from decimal import Decimal as D
from functools import cache
from pathlib import Path
from urllib.parse import urlencode

from fixture import perp_samples
from test_c2c_express import ExpressCase
from test_perp_funding import SLOTS, STEP, WINDOW, prepare_window

BASE = "/funding/cover"
HERE = Path(__file__).resolve().parent.parent


@cache
def driver():
    if os.getenv("COVER_DRIVER"):
        return Path(os.environ["COVER_DRIVER"]).resolve()
    cmd = [
        "cargo",
        "test",
        "--locked",
        "--bin",
        "exchange-server",
        "--no-run",
        "--message-format=json",
    ]
    raw = subprocess.check_output(cmd, cwd=HERE, text=True)
    return Path(
        next(
            v["executable"]
            for v in map(json.loads, raw.splitlines())
            if v.get("executable") and v.get("profile", {}).get("test")
        )
    )


def seed_elapsed(f, symbol, mark):
    """Provide just the elapsed portion of this period in a disposable test instance."""
    with closing(sqlite3.connect(f.db)) as db, db:
        db.execute("BEGIN IMMEDIATE")
        (end,) = db.execute(
            "SELECT ends_ms FROM perp_funding_windows WHERE symbol=?", (symbol,)
        ).fetchone()
        start = end - WINDOW
        n = min(SLOTS, (time.time_ns() // 1_000_000 - start) // STEP)
        if n <= 0:
            db.execute(
                "DELETE FROM perp_funding_observations WHERE symbol=?", (symbol,)
            )
            db.execute(
                "UPDATE perp_funding_windows SET samples=0,weights=0,weighted=0,last_slot=0,last_good=0,quality='waiting' WHERE symbol=?",
                (symbol,),
            )
            return
        index = mark * 10**8
        rows = [
            (symbol, t, index, index - 1, index + 1, 0, t + 5, t - 100)
            for t in range(start, start + n * STEP, STEP)
        ]
        db.execute("DELETE FROM perp_funding_observations WHERE symbol=?", (symbol,))
        perp_samples(db, [(symbol, t[-1], index, index) for t in rows])
        db.executemany(
            "INSERT INTO perp_funding_observations VALUES(?,?,?,?,?,?,?,?)", rows
        )
        last = rows[-1][1]
        db.execute(
            """UPDATE perp_funding_windows SET last_slot=?,last_good=?,samples=?,weights=?,weighted=0,
                 quality='sampled',bid=?,ask=?,index_price=? WHERE symbol=?""",
            (last, last, n, n * (n + 1) // 2, index - 1, index + 1, index, symbol),
        )


def settle_fixture(
    f, end, symbol="BTC", mark=60000, premium=0, samples=SLOTS, fail=False, extra=()
):
    # Existing grants, order timestamps, signatures, receipts and identities
    # stay untouched. Only supply missing observations in a disposable ledger.
    exe = driver()
    f.stop()
    try:
        with closing(sqlite3.connect(f.db)) as db, db:
            db.execute(
                "DELETE FROM perp_funding_observations WHERE symbol=?", (symbol,)
            )
            prepare_window(db, symbol, end, [premium] * samples, mark)
            for other, price in extra:
                db.execute(
                    "DELETE FROM perp_funding_observations WHERE symbol=?", (other,)
                )
                prepare_window(db, other, end, [premium] * samples, price)
            if fail:
                db.execute(
                    "CREATE TRIGGER reject_income BEFORE INSERT ON movements WHEN NEW.reason='永续资金费收入' BEGIN SELECT RAISE(ABORT,'fixture-funding-cover'); END"
                )
        (f.path / "funding-cover.test").write_text(str(end))

        def run():
            return subprocess.run(
                [
                    exe,
                    "--ignored",
                    "--exact",
                    "funding_cover::tests::cross_fixture_cutoff",
                    "--nocapture",
                ],
                cwd=f.path,
                timeout=35,
                capture_output=True,
                text=True,
            )

        if fail:
            bad = run()
            assert bad.returncode != 0 and "fixture-funding-cover" in bad.stderr, (
                bad.stdout,
                bad.stderr,
            )
            with closing(sqlite3.connect(f.db)) as db, db:
                assert db.execute(
                    "SELECT count(*) FROM funding_cover_results"
                ).fetchone() == (0,)
                assert db.execute(
                    "SELECT count(*) FROM movements WHERE reason LIKE '资金费补足%'"
                ).fetchone() == (0,)
                assert db.execute(
                    "SELECT count(*) FROM perp_funding_periods WHERE ends_ms=?", (end,)
                ).fetchone() == (0,)
                db.execute("DROP TRIGGER reject_income")
        for _ in range(2):
            done = run()
            assert done.returncode == 0 and "1 passed" in done.stdout, (
                done.stdout,
                done.stderr,
            )
    finally:
        f.start()


def spec(f, user, source="funding", cap="1", keep="0", symbol="BTC"):
    x = f.api(BASE + "?symbol=" + symbol, user)
    return dict(
        symbol=symbol,
        endsMs=x["endsMs"],
        source=source,
        cap=cap,
        keep=keep,
        previous=x["previous"],
    )


def confirm(q):
    return dict(kind="funding_cover", terms=q["terms"], stamp=q["stamp"])


class FundingCover(ExpressCase):
    sandbox = True

    def setUp(self):
        super().setUp()
        self.a, self.uid, self.credentials = self.user("payer")
        self.b, self.other, _ = self.user("receiver")
        for t in (self.a, self.b):
            self.f.cmd(t, "sandbox_fund")
            self.move(t, "futures", 60)
        self.wait_for(
            lambda: (self.f.api("/market?venue=perp&symbol=BTC")["mark"] or {}).get(
                "fresh"
            )
        )
        self.pair(self.a, self.b, "0.01")
        seed_elapsed(self.f, "BTC", 60000)

    def pair(self, buyer, seller, q):
        for t, side in ((buyer, "buy"), (seller, "sell")):
            self.order(t, side, q, "60000", venue="perp", sym="BTC", leverage=10)

    def preview(self, token=None, **opts):
        t = token or self.a
        return self.f.api(BASE + "/preview", t, spec(self.f, t, **opts))

    def arm(self, t=None, **opts):
        return self.f.api(
            "/command", t or self.a, confirm(self.preview(t, **opts)), uuid.uuid4().hex
        )

    def history(self, t=None, want=200, **kw):
        return (
            self.f.api(BASE + "/history?" + urlencode(kw), t or self.a, want=want)[
                "items"
            ]
            if want == 200
            else self.f.api(BASE + "/history?" + urlencode(kw), t or self.a, want=want)
        )

    def audit(self, count, draws):
        audit = self.f.api("/staff/ledger/audit", self.admin)
        self.assertEqual(
            [audit[k] for k in ["fundingCovers", "fundingCoverDraws", "mismatches"]],
            [count, draws, 0],
            audit["issues"],
        )
        for name in ["audit-wallets", "audit-funding", "audit-support"]:
            self.f.cli(name)

    def test_once_full_gap_after_restart_keeps_margin_ticket_and_atomic_rollback(self):
        f = self.f
        q = self.preview()
        key = uuid.uuid4().hex
        x = f.api("/command", self.a, confirm(q), key)
        self.assertEqual(self.wallet(self.a), 940)
        self.assertEqual(self.wallet(self.a, "futures"), 0)
        self.assertEqual(self.history()[0]["state"], "armed")
        self.assertEqual(
            f.api(BASE + "?symbol=BTC", self.a)["active"]["id"], x["cover"]
        )
        ref = dict(type="funding_cover", id=x["cover"])
        f.cmd(self.b, "ticket", receipt=ref, body="其他人的授权", want=422)
        ticket = f.cmd(self.a, "ticket", receipt=ref, body="查询补足")["id"]
        f.cmd(self.support, "claim_ticket", id=ticket)
        self.audit(1, 0)
        settle_fixture(f, x["endsMs"], fail=True)
        r = self.history()[0]
        self.assertEqual(
            (r["state"], r["expected"], r["amount"], r["remaining"]),
            ("covered", "0.06", "0.06", "0"),
        )
        self.assertEqual(int(r["credit"]), int(r["debit"]) + 1)
        self.assertEqual(self.wallet(self.a), D("939.94"))
        self.assertEqual(self.wallet(self.a, "futures"), 0)
        self.assertEqual(self.wallet(self.a, "futures", field="held"), 60)
        self.assertEqual(self.wallet(self.b, "futures"), D(".06"))
        self.assertEqual(f.api("/command", self.a, confirm(q), key), x)
        self.assertEqual(f.api(BASE + "/resolve", self.a, confirm(q), key)["item"], x)
        proof = f.api("/tickets/" + ticket + "/messages", self.support)["caseReceipt"]
        self.assertEqual(proof["initial"]["state"], "armed")
        self.assertEqual(proof["current"]["state"], "covered")
        self.assertFalse(
            set(proof["current"])
            & {"owner", "sourceBefore", "futuresBefore", "keep", "generation", "intent"}
        )
        self.assertEqual(
            f.api("/tickets/records?type=funding_cover", self.a)["items"][0]["key"], ref
        )
        self.audit(1, 1)

    def test_two_markets_cannot_spend_the_same_free_balance_and_transfers_are_not_pnl(
        self,
    ):
        f = self.f
        for t, side in ((self.a, "buy"), (self.b, "sell")):
            self.move(t, "futures", 10)
            self.order(t, side, "1", 100, venue="perp", sym="SOL", leverage=10)
        seed_elapsed(f, "SOL", 100)
        first = self.arm(symbol="SOL", keep="929.94")
        second = self.arm(keep="929.94")
        self.assertEqual(first["endsMs"], second["endsMs"])
        settle_fixture(f, first["endsMs"], extra=[("SOL", 100)])
        # Existing scheduler settles BTC before SOL, regardless of grant order.
        btc, sol = self.history()
        self.assertEqual(
            [btc["state"], btc["sourceBefore"], btc["amount"]],
            ["covered", "930", "0.06"],
        )
        self.assertEqual(
            [sol["state"], sol["sourceBefore"], sol["remaining"]],
            ["empty", "929.94", "0.01"],
        )
        self.assertEqual(self.wallet(self.a), D("929.94"))
        self.assertEqual(self.wallet(self.a, "futures", field="held"), D("69.99"))
        pnl = f.api("/positions/pnl?period=7d", self.a)
        t = pnl["totals"]
        self.assertEqual(
            [t["netTransfer"], t["pnl"], t["fundingOut"], t["incomeCount"]],
            ["70.06", "-0.07", "0.07", 2],
        )
        d = pnl["days"][-1]

        def details(category):
            return f.api(
                "/positions/pnl/entries?"
                + urlencode(
                    dict(
                        zone=pnl["zone"],
                        asset=pnl["asset"],
                        day=d["day"],
                        snapshot=d["snapshot"],
                        category=category,
                    )
                ),
                self.a,
            )["items"]

        self.assertEqual(details("transfer")[0]["ref"], btc["id"])
        self.assertEqual(
            [row["category"] for row in details("income")], ["funding", "funding"]
        )
        self.audit(2, 1)

    def test_negative_rate_short_pays_spot_floor_partial_margin_and_balances(self):
        self.move(self.b, "spot", "1")
        x = self.arm(self.b, source="spot", cap="1", keep="0.97")
        self.arm()
        settle_fixture(self.f, x["endsMs"], premium=-70000)
        b = self.history(self.b)[0]
        self.assertEqual(
            (b["state"], b["amount"], b["expected"], b["remaining"]),
            ("partial", "0.03", "0.12", "0.09"),
        )
        self.assertEqual(self.wallet(self.b, "spot"), D(".97"))
        self.assertEqual(self.wallet(self.b, "futures", field="held"), D("59.91"))
        self.assertEqual(self.history()[0]["state"], "no_charge")
        self.audit(2, 1)

    def test_mixed_sides_aggregate_gross_not_incoming_and_live_cap(self):
        for t in (self.a, self.b):
            self.move(t, "futures", "60.01")
        self.pair(self.b, self.a, "0.01")
        x = self.arm(cap="0.04")
        self.arm(self.b, source="spot")
        settle_fixture(self.f, x["endsMs"])
        r = self.history()[0]
        self.assertEqual(
            [r[k] for k in ["futuresBefore", "state", "amount", "remaining"]],
            ["0.01", "partial", "0.04", "0.01"],
        )
        self.assertEqual(self.history(self.b)[0]["state"], "empty")
        self.assertEqual(self.wallet(self.a, "futures"), D(".06"))
        self.assertEqual(self.wallet(self.a, "futures", field="held"), D("119.99"))
        self.audit(2, 1)

    def test_cancel_duplicate_nonce_stale_signed_terms_and_owner_scope(self):
        f = self.f
        q = self.preview()
        stale = self.preview()
        broken = deepcopy(q)
        broken["terms"]["spec"]["keep"] = "400"
        f.api("/command", self.a, confirm(broken), uuid.uuid4().hex, want=422)
        f.api("/command", self.b, confirm(q), uuid.uuid4().hex, want=422)
        key = uuid.uuid4().hex
        with ThreadPoolExecutor(4) as pool:
            out = list(
                pool.map(lambda _: f.api("/command", self.a, confirm(q), key), range(6))
            )
        self.assertTrue(all(v == out[0] for v in out))
        x = out[0]
        self.assertEqual(self.history(self.b, reference=x["cover"]), [])
        self.history(self.support, 403, scope="platform")
        self.history(self.a, 422, uid=self.other)
        self.assertEqual(
            self.history(self.admin, scope="platform", uid=self.uid), self.history()
        )
        f.cmd(self.a, "stop_funding_cover", owner=self.uid, cover=x["cover"])
        f.api("/command", self.a, confirm(stale), uuid.uuid4().hex, want=422)
        q = self.preview()
        nonce = uuid.uuid4().hex
        self.assertEqual(
            f.api(BASE + "/resolve", self.a, confirm(q), nonce)["status"], "abandoned"
        )
        f.api("/command", self.a, confirm(q), nonce, want=409)
        settle_fixture(f, x["endsMs"])
        self.assertEqual(self.history()[0]["state"], "stopped")
        self.assertEqual(self.wallet(self.a), 940)
        self.assertEqual(self.wallet(self.a, "futures", field="held"), D("59.94"))
        self.audit(1, 0)

    def test_recheck_sampling_threshold_before_accepting_and_allow_a_new_grant_after_stop(
        self,
    ):
        f = self.f
        x = self.arm()
        f.cmd(self.a, "stop_funding_cover", owner=self.uid, cover=x["cover"])
        q = self.preview()
        self.assertEqual(q["terms"]["spec"]["previous"], x["cover"])
        with closing(sqlite3.connect(f.db)) as db, db:
            # Exercise the cutoff guard without waiting eight hours or changing system time.
            db.execute(
                "UPDATE perp_funding_windows SET samples=0,last_slot=ends_ms-5000,quality='depth' WHERE symbol='BTC'"
            )
        self.assertFalse(f.api(BASE + "?symbol=BTC", self.a)["possible"])
        f.api(BASE + "/preview", self.a, q["terms"]["spec"], want=422)
        f.api("/command", self.a, confirm(q), uuid.uuid4().hex, want=422)
        self.assertEqual(len(self.history()), 1)
        seed_elapsed(f, "BTC", 60000)
        y = self.arm()
        self.assertNotEqual(x["cover"], y["cover"])
        settle_fixture(f, y["endsMs"])
        self.assertEqual(
            [row["state"] for row in self.history()], ["covered", "stopped"]
        )
        self.audit(2, 1)

    def test_frozen_device_change_and_missed_window_never_move_funds(self):
        x = self.arm()
        self.arm(self.b)
        seed_elapsed(self.f, "SOL", 100)
        self.arm(self.b, symbol="SOL")
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="补足授权冻结",
        )
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE account_devices SET generation=generation+1 WHERE uid=?",
                (self.other,),
            )
        settle_fixture(self.f, x["endsMs"])
        self.assertEqual(self.history()[0]["state"], "blocked")
        self.assertEqual(
            self.history(self.admin, scope="platform", uid=self.other, symbol="BTC")[0][
                "state"
            ],
            "device",
        )
        self.assertEqual(
            self.history(self.admin, scope="platform", uid=self.other, symbol="SOL")[0][
                "state"
            ],
            "waived",
        )
        self.audit(3, 0)
