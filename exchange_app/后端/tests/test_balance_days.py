"""Daily balances are sums of wallet movements, including zero-net transfers."""

import sqlite3
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
from urllib.parse import urlencode

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service

ROOT = "/wallets/balance-days"
ROWS = ROOT + "/entries"


class BalanceDays(ExpressCase):
    sandbox = True

    def setUp(self):
        super().setUp()
        self.a, self.uid, _ = self.user("原币余额")
        self.f.cmd(self.a, "sandbox_fund")
        self.move(self.a, "spot", 300)

    def report(self, token=None, want=200, **changes):
        q = {"asset": "USDT", "zone": "UTC+8"}
        if "start" not in changes:
            q["period"] = "7d"
        return self.f.api(
            ROOT + "?" + urlencode({**q, **changes}), token or self.a, want=want
        )

    def details(self, item, token=None, want=200, **changes):
        q = {
            "asset": "USDT",
            "zone": "UTC+8",
            "day": item["day"],
            "snapshot": item["snapshot"],
        }
        return self.f.api(
            ROWS + "?" + urlencode({**q, **changes}), token or self.a, want=want
        )

    def test_transfer_freeze_fill_and_selected_wallet(self):
        self.f.cmd(self.a, "sandbox_trade_assets")
        self.move(self.a, "spot", ".1", "ETH")
        self.assertEqual(
            self.report(asset="ETH")["items"][-1]["balance"]["total"], "0.5"
        )
        self.order(self.a, "buy", ".05", 1900)
        r = self.report()
        self.assertEqual(len(r["items"]), 7)
        self.assertEqual(r["opening"], {"free": "0", "held": "0", "total": "0"})
        item = r["items"][-1]
        self.assertEqual(
            item["balance"], {"free": "905", "held": "95", "total": "1000"}
        )
        self.assertEqual(item["count"], 4)
        a = self.report(wallet="spot")["items"][-1]
        self.assertEqual(a["balance"], {"free": "205", "held": "95", "total": "300"})
        self.assertEqual(len(self.details(a, wallet="spot")["items"]), 2)
        b, _, _ = self.user("卖出")
        self.f.cmd(b, "sandbox_trade_assets")
        self.move(b, "spot", ".01", "ETH")
        self.order(b, "sell", ".01", 1900)
        now = self.report()["items"][-1]
        self.assertEqual(now["balance"], {"free": "905", "held": "76", "total": "981"})
        self.assertEqual(
            self.report(asset="ETH")["items"][-1]["balance"]["total"], "0.51"
        )
        self.assertEqual(len(self.details(item)["items"]), 4)
        self.f.cli("audit-wallets")

    def test_snapshot_is_bound_to_day_owner_actor_wallet_and_asset(self):
        f = self.f
        other, _, _ = self.user("无关用户")
        f.api(ROOT + "?zone=UTC&asset=USDT", want=401)
        item = self.report()["items"][-1]
        for change in (
            {"zone": "UTC"},
            {"wallet": "spot"},
            {"asset": "ETH"},
            {"day": "2024-03-01"},
            {"snapshot": "0." + "a" * 64},
            {"snapshot": "9" * 1000},
            {"before": 0},
            {"limit": 81},
        ):
            self.details(item, want=422, **change)
        self.details(item, other, want=422)
        target = {"scope": "platform", "uid": self.uid}
        self.report(other, want=403, **target)
        self.report(self.support, want=403, **target)
        self.report(self.admin, want=403)
        self.details(item, self.admin, want=422, **target)
        self.details(item, self.support, want=403, **target)
        adm = self.report(self.admin, **target)
        self.assertEqual(adm["items"][-1]["balance"], item["balance"])
        got = self.details(adm["items"][-1], self.admin, **target)
        self.assertEqual(got["items"], self.details(item)["items"])
        self.assertNotEqual(item["snapshot"], adm["items"][-1]["snapshot"])

    def test_paging_after_transfers_and_restart_does_not_move_snapshot(self):
        r = self.report()["items"][-1]
        self.move(self.a, "futures", "100")
        self.move(self.a, "funding", "25", source="spot")
        self.f.stop()
        self.f.start()
        old = self.details(r, limit=2)
        last = self.details(r, limit=2, before=old["next"])
        self.assertIsNone(last["next"])
        rows = old["items"] + last["items"]
        self.assertEqual(len({x["seq"] for x in rows}), 3)
        self.assertEqual([x["wallet"] for x in rows], ["spot", "funding", "funding"])
        current = self.report()["items"][-1]
        self.assertEqual(current["count"], 7)
        self.assertEqual(current["balance"], r["balance"])
        self.assertNotEqual(current["snapshot"], r["snapshot"])

    def test_timezone_midnight_leap_day_zero_activity_and_historical_open(self):
        # Re-date the three real test entries around 16:00 UTC on leap day.
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE movements SET created=strftime('%s','2024-02-29 16:00:00') - CASE WHEN reason LIKE '领取%' THEN 1 ELSE 0 END WHERE uid=?",
                (self.uid,),
            )
        q = {"start": "2024-02-29", "end": "2024-03-02"}
        a, b, c = self.report(**q)["items"]
        self.assertEqual([a["count"], b["count"], c["count"]], [1, 2, 0])
        self.assertEqual(b["delta"], {"total": "0", "free": "0", "held": "0"})
        self.assertEqual(c["balance"], a["balance"])
        self.assertIsNone(c["snapshot"])
        self.assertEqual(len(self.details(b)["items"]), 2)
        self.assertEqual(
            [x["count"] for x in self.report(zone="UTC", **q)["items"]], [3, 0, 0]
        )
        funding = self.report(start="2024-03-01", end="2024-03-01", wallet="funding")
        self.assertEqual(funding["opening"]["total"], "1000")
        self.assertEqual(funding["items"][0]["delta"]["free"], "-300")
        self.assertEqual(self.report()["opening"]["total"], "1000")

    def test_bounds_and_zero_holding(self):
        for q in [
            {"zone": "UTC-8"},
            {"start": "2024-01-01", "end": "2024-04-02"},
            {"start": "2024-02-31", "end": "2024-03-01"},
            {"period": "0d"},
            {"start": "2999-01-01", "end": "2999-01-01"},
            {"start": "2024-02-01"},
            {"asset": "FOO"},
            {"wallet": "commission"},
        ]:
            self.report(want=422, **q)
        self.assertEqual(
            len(self.report(start="2024-01-01", end="2024-04-01")["items"]), 92
        )
        self.assertEqual(len(self.report(period="90d")["items"]), 90)
        self.assertTrue(
            all(
                x["snapshot"] is None and x["balance"]["total"] == "0"
                for x in self.report(asset="XLAN")["items"]
            )
        )

    def test_parallel_transfer_pairs_never_expose_an_intermediate_balance(self):
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:

            def worker():
                for _ in range(12):
                    peer.cmd(
                        self.a,
                        "transfer",
                        asset="USDT",
                        quantity="1",
                        **{"from": "spot", "to": "funding"},
                    )

            task = pool.submit(worker)
            for _ in range(18):
                r = self.report()["items"][-1]
                self.assertEqual(r["count"] % 2, 1)
                self.assertEqual(r["balance"]["total"], "1000")
                rows = self.details(r, limit=40)["items"]
                self.assertEqual(len(rows), r["count"])
                self.assertEqual(sum(D(x["free_delta"]) for x in rows), 1000)
            task.result()
        self.f.cli("audit-wallets")

    def test_large_opposite_movements_do_not_overflow_sqlite_and_gaps_fail_closed(self):
        with closing(sqlite3.connect(self.f.db)) as db, db:
            at = db.execute(
                "SELECT MAX(created) FROM movements WHERE uid=?", (self.uid,)
            ).fetchone()[0]
            n = 9_000_000_000_000_000_000
            for i in range(4):
                free, held = (n, 0) if not i % 2 else (0, n)
                df, dh = (n, 0) if i == 0 else (n, -n) if not i % 2 else (-n, n)
                db.execute(
                    "INSERT INTO movements(ref,uid,wallet,asset,reason,created,free_delta,held_delta,free_after,held_after) VALUES ('test',?,'funding','XLAN','test',?,?,?,?,?)",
                    (self.uid, at, df, dh, free, held),
                )
            db.execute(
                "INSERT INTO wallets(uid,wallet,asset,free,held) VALUES (?,'funding','XLAN',0,?)",
                (self.uid, n),
            )
        try:
            entry = self.report(asset="XLAN")["items"][-1]
            self.assertEqual(
                entry["balance"],
                {"free": "0", "held": "90000000000", "total": "90000000000"},
            )
            with closing(sqlite3.connect(self.f.db)) as db, db:
                db.execute(
                    "UPDATE wallets SET held=held-1 WHERE uid=? AND asset='XLAN'",
                    (self.uid,),
                )
            self.report(asset="XLAN", want=422)
        finally:
            with closing(sqlite3.connect(self.f.db)) as db, db:
                db.execute(
                    "DELETE FROM movements WHERE uid=? AND asset='XLAN' AND ref='test'",
                    (self.uid,),
                )
                db.execute(
                    "DELETE FROM wallets WHERE uid=? AND asset='XLAN'", (self.uid,)
                )
