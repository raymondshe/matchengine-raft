"""Legitimate concurrent submissions, read-only replays and atomic withdrawal of unseen requests."""

import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service


def key():
    return uuid.uuid4().hex


def buy(price="1000"):
    return dict(
        kind="order",
        side="buy",
        venue="spot",
        symbol="ETH",
        wallet="spot",
        type="limit",
        price=price,
        quantity="0.01",
    )


class TradingQueue(ExpressCase):
    def setUp(self):
        super().setUp()
        self.f.stop()
        self.f.env.update(EXCHANGE_TRADING_INFLIGHT="8", EXCHANGE_ACCOUNT_INFLIGHT="4")
        self.f.start()

    def customer(self, label):
        t, owner, credentials = self.user(label)
        self.credit(t, 200)
        self.move(t, "spot", 200)
        return t, owner, credentials

    def stats(self):
        return self.f.api("/staff/overview", self.admin)["tradingQueue"]

    def test_original_receipt_on_read_pool_even_while_new_writer_is_waiting(self):
        t, owner, _ = self.customer("early-replay")
        body = buy()
        n = key()
        first = self.f.api("/command", t, body, n)
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute("BEGIN IMMEDIATE")
            try:
                started = time.monotonic()
                self.assertEqual(self.f.api("/command", t, body, n), first)
                self.assertLess(time.monotonic() - started, 1.0)
                self.f.api("/command", t, {**body, "price": "1002"}, n, want=422)
                read = self.f.api("/orders/requests/receipt", t, body, n)
                self.assertEqual(
                    read, dict(owner=owner, operation=n, status="posted", item=first)
                )
                self.assertEqual(
                    self.f.api("/orders/receipt", t, body, n),
                    dict(owner=owner, item=first),
                )
                self.f.api("/command", "", body, key(), want=401)
                self.f.api("/command", t, body, key(), want=401, device="0" * 64)
                self.assertEqual(self.stats()["inFlight"], 0)
            finally:
                db.rollback()
        self.assertEqual(self.stats()["replayed"], 1)
        self.assertEqual(self.wallet(t, "spot", field="held"), 10)

    def test_account_and_process_admission_reserve_fifo_and_exact_retry(self):
        a, uid, _ = self.customer("queue-a")
        b, _, _ = self.customer("queue-b")
        c, _, _ = self.customer("queue-c")
        original = self.f.api("/command", a, buy(), key())
        cancelled = dict(kind="cancel_order", id=original["id"])

        def refused(who, body, n, code, scope):
            raw = json.dumps(body).encode()
            req = Request(self.f.base + "/api/command", data=raw,
                          headers=self.f.request_headers('/command', 'POST', raw, who, n))
            with self.assertRaises(HTTPError) as caught:
                urlopen(req, timeout=2)
            with caught.exception as err:
                self.assertEqual(err.code, code)
                self.assertEqual(err.headers["Retry-After"], "1")
                obj = json.load(err)
                self.assertEqual(
                    (obj["code"], obj["scope"], obj["retryAfterMs"]),
                    ("TRADE_QUEUE_BUSY", scope, 1000),
                )

        def wait_n(n):
            self.wait_for(lambda: self.stats()["inFlight"] == n, 4)

        rows = []
        retry = key()
        gate = key()
        with ThreadPoolExecutor(10) as ex, closing(sqlite3.connect(self.f.db)) as db:
            db.execute("BEGIN IMMEDIATE")
            try:
                for i, tok in enumerate([a, a, a, b, b, b, c]):
                    nonce = key()
                    body = buy(str(1001 + i))
                    job = ex.submit(self.f.api, "/command", tok, body, nonce)
                    rows.append((nonce, job))
                    wait_n(i + 1)
                    if i == 2:
                        refused(a, buy(), retry, 429, "account")
                refused(c, buy(), key(), 503, "process")
                self.assertEqual(
                    self.f.api("/orders/requests/receipt", a, buy(), retry)["status"],
                    "missing",
                )
                reduced = ex.submit(self.f.api, "/command", a, cancelled, gate)
                wait_n(8)
                refused(c, cancelled, key(), 503, "process")
                refused(a, cancelled, key(), 429, "account")
                stats = self.stats()
                self.assertEqual(
                    (
                        stats["waitingReductions"],
                        stats["capacity"],
                        stats["ordinaryCapacity"],
                        stats["ordinaryAccountCapacity"],
                    ),
                    (1, 8, 7, 3),
                )
            finally:
                db.rollback()
            self.assertEqual(reduced.result(), {"ok": True})
            self.assertTrue(all(job.result()["state"] == "open" for _, job in rows))
        with closing(sqlite3.connect(self.f.db)) as db:

            def seq(n):
                return db.execute(
                    "SELECT rowid FROM commands WHERE nonce=?", (n,)
                ).fetchone()[0]

            ids = [seq(n) for n, _ in rows]
            self.assertEqual(ids, sorted(ids))
            self.assertLess(seq(gate), ids[1])
            self.assertIsNone(
                db.execute(
                    "SELECT 1 FROM commands WHERE uid=? AND nonce=?", (uid, retry)
                ).fetchone()
            )
        self.assertEqual(
            self.f.api("/orders/requests/receipt", a, cancelled, gate)["item"],
            {"ok": True},
        )
        after = self.f.api("/command", a, buy(), retry)
        self.assertEqual(self.f.api("/command", a, buy(), retry), after)
        s = self.stats()
        self.assertEqual(
            (s["peak"], s["inFlight"], s["accountBusy"], s["processBusy"]), (8, 0, 2, 2)
        )
        self.f.api("/staff/overview", self.support, want=403)

    def test_reserved_slot_executes_a_funded_perpetual_close_under_full_ordinary_load(
        self,
    ):
        long, _, _ = self.customer("queue-long")
        short, _, _ = self.customer("queue-short")
        third, _, _ = self.customer("queue-third")
        for trader in [long, short]:
            self.credit(trader, 100)
            self.move(trader, "futures", 100)
        terms = dict(sym="SOL", venue="perp", leverage=5)
        self.order(long, "buy", ".2", 100, **terms)
        self.order(short, "sell", ".2", 100, **terms)
        lot = self.f.api("/positions/risk?symbol=SOLUSDT", long)["selected"]["id"]
        self.order(short, "buy", ".2", 100, intent="close", contract=lot, **terms)
        close = dict(
            kind="order",
            type="limit",
            symbol="SOL",
            venue="perp",
            side="sell",
            quantity="0.2",
            price="100",
            leverage=5,
            intent="close",
            contract=lot,
        )
        original = key()
        with (
            ThreadPoolExecutor(8) as clients,
            closing(sqlite3.connect(self.f.db)) as connection,
        ):
            connection.execute("BEGIN IMMEDIATE")
            try:
                queued = [
                    clients.submit(self.f.api, "/command", who, buy(), key())
                    for who in [long] * 3 + [short] * 3 + [third]
                ]
                self.wait_for(lambda: self.stats()["inFlight"] == 7, 4)
                refused = self.f.api(
                    "/command", long, {**close, "contract": ""}, key(), want=429
                )
                self.assertEqual(refused["scope"], "account")
                final = clients.submit(self.f.api, "/command", long, close, original)
                self.wait_for(lambda: self.stats()["waitingReductions"] == 1, 4)
            finally:
                connection.rollback()
            ack = final.result()
            self.assertTrue(all(job.result()["state"] == "open" for job in queued))
        self.assertEqual((ack["state"], ack["filled"]), ("filled", "0.2"))
        self.assertEqual(self.f.api("/command", long, close, original), ack)
        receipt = self.f.api("/orders/receipt?order=" + ack["id"], long)
        self.assertEqual(receipt["detail"]["closeSettlement"]["quantity"], "0.2")
        self.assertEqual(len(receipt["items"]), 1)
        for trader in [long, short]:
            self.assertEqual(self.wallet(trader, "futures"), 100)
            self.assertEqual(self.wallet(trader, "futures", "USDT", "held"), 0)
        self.f.api("/staff/trading-queue", self.support, want=403)
        self.assertEqual(self.f.api("/staff/trading-queue", self.admin)["peak"], 8)

    def test_end_races_orders_across_processes_and_cannot_undo_a_posted_order(self):
        t, uid, _ = self.customer("fence-owner")
        other, _, _ = self.customer("fence-other")
        check = "/orders/requests/receipt"
        end = "/orders/requests/abandon"
        b = buy()
        first = key()
        self.assertEqual(self.f.api(check, t, b, first)["status"], "missing")
        ended = self.f.api(end, t, b, first)
        self.assertEqual(
            ended, dict(owner=uid, operation=first, status="abandoned", item=None)
        )
        self.f.api("/command", t, b, first, want=409)
        self.assertEqual(self.f.api(end, t, b, first), ended)
        self.f.api(check, t, {**b, "price": "1001"}, first, want=422)
        self.f.api(end, t, dict(kind="transfer"), key(), want=422)
        self.assertEqual(self.f.api(check, other, b, first)["status"], "missing")
        self.f.api(end, "", b, key(), want=401)
        self.assertEqual(self.wallet(t, "spot", field="held"), 0)
        posted = self.f.api("/command", t, b, key())
        cancel = dict(kind="cancel_order", id=posted["id"])
        n = key()
        self.f.api(end, t, cancel, n)
        self.f.api("/command", t, cancel, n, want=409)
        self.assertEqual(
            self.f.api("/orders/receipt?order=" + posted["id"], t)["detail"]["state"],
            "open",
        )
        ok = self.f.api("/command", t, cancel, key())
        self.assertEqual(ok, {"ok": True})
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:
            for i in range(10):
                nonce = key()
                gate = Barrier(2)

                def send():
                    gate.wait(5)
                    return peer.api("/command", t, b, nonce, want=(200, 409))

                future = pool.submit(send)
                gate.wait(5)
                out = self.f.api(end, t, b, nonce)
                execution = future.result()
                self.assertEqual(peer.api(check, t, b, nonce), out)
                if out["status"] == "posted":
                    self.assertEqual(execution, out["item"])
                    self.f.api(
                        "/command",
                        t,
                        dict(kind="cancel_order", id=execution["id"]),
                        key(),
                    )
                else:
                    self.assertEqual(out["status"], "abandoned")
                    self.assertIn("error", execution)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.f.api(check, t, b, first), ended)
        self.assertEqual(self.wallet(t, "spot", field="held"), 0)
        self.assertEqual(self.wallet(t, "spot"), 200)

    def test_old_device_cannot_replay_or_read_the_new_sessions_receipts(self):
        t, _, creds = self.customer("restored-device")
        oldbody = buy()
        n = key()
        original = self.f.api("/command", t, oldbody, n)
        device = key() + key()
        new = self.f.api(
            "/login",
            data={**creds, **self.f.email_proof("device", creds, device)},
            device=device,
        )["token"]
        self.f.api("/command", t, oldbody, n, want=401)
        self.f.api("/orders/requests/receipt", t, oldbody, n, want=401)
        self.assertEqual(
            self.f.api("/orders/requests/receipt", new, oldbody, n, device=device)[
                "item"
            ],
            original,
        )
