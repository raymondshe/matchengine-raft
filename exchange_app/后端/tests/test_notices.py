"""Prove the customer inbox against the journal, authenticated sockets and the order book."""

import sqlite3
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

import test_pay_refunds as refunds
from test_account_stream import SNAPSHOT, PrivateSocket
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service

FULL = SNAPSHOT + "&c2cStream=1&riskStream=1&noticeStream=1"


class Notices(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.aid, _ = self.user("history-owner")
        self.b, self.bid, _ = self.user("history-peer")
        for who in (self.a, self.b):
            self.credit(who, 1000)
            self.move(who, "spot", 500)
            self.move(who, "futures", 300)
        self.credit(self.a, 1, native=True)
        self.move(self.a, "spot", 1, "ETH")

    def page(self, lane="funds", token=None, want=200, **kw):
        return self.f.api(
            "/notices?" + urlencode(dict(lane=lane, **kw)),
            self.a if token is None else token,
            want=want,
        )

    def snap(self, token=None):
        return self.f.api(FULL, token or self.a)["accountStream"]

    def mark(self, key, lane="funds", through=False, server=None, want=200):
        return (server or self.f).api(
            "/notices/read",
            self.a,
            dict(owner=self.aid, key=key, lane=lane, through=through),
            want=want,
        )

    def mute(self, rev, muted, lane="funds", want=200, server=None):
        return (server or self.f).api(
            "/notices/preference",
            self.a,
            dict(owner=self.aid, revision=rev, lane=lane, muted=muted),
            want=want,
        )

    def test_only_own_funds_exact_delta_and_read_cursor_survives_a_new_arrival(self):
        f = self.f
        allrows = self.page()
        entries = allrows["items"]
        journal = f.api("/wallets/history", self.a)["items"]
        self.assertEqual([e["key"] for e in entries], [r["seq"] for r in journal])
        for r, e in zip(journal, entries):
            self.assertFalse(e["read"])
            self.assertEqual(
                {k: r[k] for k in e["item"] if k != "refund_original"},
                {k: v for k, v in e["item"].items() if k != "refund_original"},
            )
        top = entries[0]["key"]
        self.assertTrue(allrows["summary"]["funds"]["unread"])
        one = self.mark(entries[1]["key"])
        self.assertEqual(self.mark(entries[1]["key"]), one)
        self.assertTrue(self.page()["items"][1]["read"])
        first = self.page(limit=1, unread="true")
        self.assertEqual(first["next"], top)
        self.assertEqual(
            self.page(before=top, limit=1, unread="true")["items"][0], entries[2]
        )
        self.move(self.a, "spot", "1")
        before = self.me(self.a)["wallets"]
        answer = self.mark(top, through=True)
        self.assertEqual(self.mark(top, through=True), answer)
        later = self.page(unread="true")["items"]
        self.assertEqual([r["item"]["reason"] for r in later], ["账户划入", "账户划出"])
        self.assertTrue(answer["summary"]["funds"]["unread"])
        self.assertFalse(
            self.mark(later[0]["key"], through=True)["summary"]["funds"]["unread"]
        )
        self.assertTrue(self.page(token=self.b)["summary"]["funds"]["unread"])
        self.assertEqual(before, self.me(self.a)["wallets"])
        self.assertFalse(self.page(unread="true")["items"])
        f.stop()
        f.start()
        self.assertFalse(self.snap()["notices"]["funds"]["unread"])
        with closing(sqlite3.connect(f.db)) as db:
            self.assertEqual(
                db.execute(
                    "select count(*) from notice_seen where uid=?", (self.aid,)
                ).fetchone(),
                (0,),
            )
        f.cli("audit-wallets")

    def test_signed_socket_opt_in_cross_process_ack_and_new_fill(self):
        f = self.f
        plain = f.api(SNAPSHOT, self.a)["accountStream"]
        self.assertNotIn("notices", plain["cursor"])
        self.assertNotIn("notices", plain)
        snap = self.snap()
        self.assertEqual(snap["cursor"]["notices"], "0")
        with second_service(f) as peer, closing(PrivateSocket(f)) as live:
            self.assertEqual(
                live.subscribe(live.proof(f, self.a), snap["cursor"])["event"], "ready"
            )
            seen = self.mark(self.page()["items"][0]["key"], through=True, server=peer)
            update = live.next("update")
            self.assertEqual(update["notices"], seen["summary"])
            self.assertNotEqual(update["cursor"]["notices"], "0")
            self.assertEqual(update["cursor"]["movements"], snap["cursor"]["movements"])
            self.mute("0", True, "trades", server=peer)
            self.assertTrue(live.next("update")["notices"]["trades"]["muted"])
            self.order(self.a, "sell", ".02", 2000)
            live.next("update")
            self.order(self.b, "buy", ".02", 2000)
            fill = live.next("update")
            self.assertEqual(fill["notices"], self.snap()["notices"])
            self.assertTrue(fill["notices"]["trades"]["unread"])
            self.assertTrue(fill["notices"]["trades"]["muted"])
            self.assertFalse(fill["notices"]["funds"]["unread"])
            self.assertEqual(
                self.page("trades")["items"][0]["key"],
                fill["executions"][0]["seq"] + ":sell",
            )
            self.mark(fill["executions"][0]["seq"] + ":sell", "trades", server=peer)
            self.assertFalse(live.next("update")["notices"]["trades"]["unread"])

    def test_each_partial_fill_fee_details_no_peer_identity_and_keyset_paging(self):
        f = self.f
        f.cmd(
            self.admin,
            "set_trade_fees",
            venue="spot",
            symbol="ETH",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )
        order = self.order(self.a, "sell", ".12", 2000)["id"]
        self.assertEqual(self.page("trades")["items"], [])
        self.order(self.b, "buy", ".01", 2000)
        self.order(self.b, "buy", ".02", 2000)
        page = self.page("trades", limit=1)
        self.order(self.b, "buy", ".03", 2000)
        tail = self.page("trades", limit=1, before=page["next"])
        self.assertEqual(tail["items"][0]["item"]["quantity"], "0.01")
        self.assertIsNone(tail["next"])
        rows = self.page("trades")["items"]
        self.assertEqual(
            [r["item"] for r in rows],
            f.api("/orders/executions?order=" + order, self.a)["items"],
        )
        self.assertNotIn(self.bid, str(rows))
        self.assertEqual(
            [r["item"]["commission"]["paid"] for r in rows], ["0.03", "0.02", "0.01"]
        )
        self.mark(page["next"], "trades", True)
        self.assertEqual(self.page("trades", unread="true")["items"], [rows[0]])
        self.assertTrue(
            all(not r["read"] for r in self.page("trades", self.b)["items"])
        )
        self.assertTrue(self.page()["summary"]["funds"]["unread"])
        self.mark(rows[0]["key"], "trades")
        self.assertFalse(self.page()["summary"]["trades"]["unread"])

    def test_imported_fill_two_sides_across_a_page_boundary(self):
        sale = self.order(self.a, "sell", ".03", 2000)["id"]
        purchase = self.order(self.b, "buy", ".03", 2000)["id"]
        with closing(sqlite3.connect(self.f.db, timeout=6)) as db:
            seq, side, ms = db.execute(
                "SELECT seq,taker_side,subsecond_ms FROM fills WHERE buy=?", (purchase,)
            ).fetchone()
            try:
                with db:
                    db.execute(
                        "UPDATE orders SET uid=? WHERE id=?", (self.aid, purchase)
                    )
                    db.execute(
                        "UPDATE fills SET taker_side=NULL,subsecond_ms=NULL WHERE seq=?",
                        (seq,),
                    )
                first = self.page("trades", limit=1)
                self.assertEqual(first["next"], str(seq) + ":buy")
                tail = self.page("trades", limit=1, before=first["next"])
                self.assertEqual(
                    [r["item"]["order"] for r in first["items"] + tail["items"]],
                    [purchase, sale],
                )
                self.assertEqual(tail["items"][0]["key"], str(seq) + ":sell")
                self.assertIsNone(tail["next"])
                self.assertEqual(self.page("trades", self.b)["items"], [])
            finally:
                with db:
                    db.execute(
                        "UPDATE orders SET uid=? WHERE id=?", (self.bid, purchase)
                    )
                    db.execute(
                        "UPDATE fills SET taker_side=?,subsecond_ms=? WHERE seq=?",
                        (side, ms, seq),
                    )

    def test_notices_for_perp_close_and_margin_trade(self):
        args = dict(venue="perp", sym="SOL", leverage=5)
        self.order(self.a, "buy", "1", 100, **args)
        self.order(self.b, "sell", "1", 100, **args)
        lot = self.me(self.a)["contracts"][0]["id"]
        self.order(self.a, "sell", ".5", 102, contract=lot, intent="close", **args)
        self.order(self.b, "buy", ".5", 102, contract=lot, intent="close", **args)
        for who, pnl in ((self.a, "1"), (self.b, "-1")):
            items = self.page("trades", who)["items"]
            self.assertEqual([r["item"]["intent"] for r in items], ["close", "open"])
            self.assertEqual(items[0]["item"]["realizedPnl"], pnl)
        self.move(self.b, "margin:ETH", 100)
        self.order(self.a, "sell", ".02", 2000)
        self.order(self.b, "buy", ".02", 2000, wallet="margin")
        self.assertEqual(
            self.page("trades", self.b)["items"][0]["item"]["wallet"], "margin:ETH"
        )
        self.assertEqual(self.page("trades")["items"][0]["item"]["wallet"], "spot")

    def test_refund_links_and_preference_scope(self):
        helper = refunds.Refunds()
        helper.a, helper.b, helper.aid, helper.bid, helper.f = (
            self.a,
            self.b,
            self.aid,
            self.bid,
            self.f,
        )
        paid = helper.origin()
        q = helper.preview(paid)["terms"]
        k, p = helper.proof(q)
        refund = helper.post(k, p)
        helper.post(k, p)
        for who, reason in [(self.a, "站内收款"), (self.b, "站内付款")]:
            first, second = self.page(token=who)["items"][:2]
            self.assertEqual(first["item"]["ref"], refund["id"])
            self.assertEqual(first["item"]["refund_original"], paid["id"])
            self.assertEqual(first["item"]["reason"], reason)
            self.assertIsNone(second["item"]["refund_original"])
            posted = self.f.api("/wallets/history", who)["items"]
            self.assertEqual(posted[0]["refund_original"], paid["id"])
            self.assertEqual(posted[0]["seq"], first["key"])
            self.assertNotIn("refund_original", posted[1])
        state = self.mute("0", True)
        self.assertEqual(self.mute("0", True), state)
        self.assertTrue(state["summary"]["funds"]["unread"])
        self.assertFalse(state["summary"]["trades"]["muted"])
        self.assertFalse(self.page(token=self.b)["summary"]["funds"]["muted"])
        self.mute("0", False, want=422)
        self.mark(self.page()["items"][0]["key"])
        self.mute("1", False, want=422)
        self.f.stop()
        self.f.start()
        s = self.snap()["notices"]["funds"]
        self.assertTrue(s["muted"])
        self.assertFalse(self.mute(s["revision"], False)["summary"]["funds"]["muted"])

    def test_unauthorized_scope_noncanonical_and_invented_positions(self):
        f = self.f
        self.page(token="", want=401)
        for token in (self.admin, self.support):
            self.page(token=token, want=403)
        # The strict query extractor rejects unknown fields before producing JSON.
        path = "/notices?lane=funds&owner=" + self.bid
        signed = Request(
            f.base + "/api" + path, headers=f.request_headers(path, "GET", token=self.a)
        )
        with self.assertRaises(HTTPError) as thrown:
            urlopen(signed, timeout=5).close()
        self.assertEqual(thrown.exception.code, 400)
        thrown.exception.close()
        self.page(limit=0, want=422)
        self.page(limit=51, want=422)
        self.page(before="01", want=422)
        self.page("trades", before="1:wrong", want=422)
        other = self.page(token=self.b)["items"][0]["key"]
        initial = self.snap()
        for key in [
            other,
            "0",
            "01",
            "+2",
            "9223372036854775807",
            "9223372036854775808",
            "1:buy",
        ]:
            self.mark(key, through=True, want=422)
        self.mark("1:sell", "trades", want=422)
        key = self.page()["items"][0]["key"]
        f.api(
            "/notices/read",
            self.a,
            dict(owner=self.bid, key=key, lane="funds", through=True),
            want=422,
        )
        f.api(
            "/notices/preference",
            self.a,
            dict(owner=self.bid, revision="0", lane="funds", muted=True),
            want=422,
        )
        f.api("/notices?lane=funds", self.a, want=401, device="e" * 64)
        self.assertEqual(self.snap(), initial)

    def test_two_workers_cannot_regress_read_progress_or_consume_new_rows(self):
        entries = self.page()["items"]
        self.move(self.a, "spot", "1")
        calls = [(e["key"], through) for e in entries for through in (False, True)]
        with second_service(self.f) as peer, ThreadPoolExecutor(6) as pool:

            def run(n):
                key, through = calls[n % len(calls)]
                self.mark(key, through=through, server=peer if n % 2 else self.f)

            list(pool.map(run, range(2 * len(calls))))
        self.assertEqual(len(self.page(unread="true")["items"]), 2)
        view = self.snap()
        self.mark(entries[-1]["key"], through=True)
        self.assertEqual(self.snap(), view)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute(
                    "UPDATE notice_state SET through_seq=0,revision=revision+1 WHERE uid=?",
                    (self.aid,),
                )
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute("DELETE FROM notice_epoch")
        self.f.cli("audit-wallets")
