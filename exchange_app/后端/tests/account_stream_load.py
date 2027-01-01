"""Read full customer executions while the ordinary fee and matching load test runs."""

import sqlite3
import time
from contextlib import closing
from decimal import Decimal

from load_market import stats
from test_account_stream import SNAPSHOT, PrivateSocket

CUSTOMER_SNAPSHOT = SNAPSHOT + "&c2cStream=1"


class Subscriptions:
    def __init__(self, stack, server, tokens, rounds, notices=False):
        self.notices = notices
        self.snapshot = CUSTOMER_SNAPSHOT + ("&noticeStream=1" if notices else "")
        self.server = server
        self.clients = []
        self.rounds = rounds
        for token in tokens:
            baseline = server.api(self.snapshot, token)["accountStream"]
            assert baseline["cursor"]["c2c"] == baseline["c2cActivity"]["revision"]
            if notices:
                assert not baseline["notices"]["trades"]["unread"]
                assert baseline["notices"]["funds"]["unread"]
            socket = stack.enter_context(closing(PrivateSocket(server)))
            socket.conn.settimeout(60)
            start = socket.subscribe(socket.proof(server, token), baseline["cursor"])
            assert start["event"] == "ready", start["event"]
            self.clients.append((token, baseline["owner"], socket, baseline["cursor"]))

    def read(self, i):
        token, uid, socket, cursor = self.clients[i]
        by_seq = {}
        lag = []
        updates = 0
        wallets = []
        while len(by_seq) < self.rounds:
            msg = socket.next()
            assert msg["owner"] == uid
            if msg["event"] == "ready":
                assert msg["cursor"] == cursor
                continue
            assert msg["event"] == "update" and msg["from"] == cursor, (
                msg["event"],
                uid,
            )
            cursor = msg["cursor"]
            updates += 1
            if "wallets" in msg:
                wallets = msg["wallets"]
            seen = time.time_ns() / 1_000_000
            if self.notices and msg.get("executions"):
                assert msg["notices"]["trades"]["unread"]
            for r in msg.get("executions", []):
                assert (
                    r["side"] == "buy"
                    and r["role"] == "taker"
                    and r["seq"] not in by_seq
                )
                assert Decimal(r["commission"]["paid"]) > 0
                by_seq[r["seq"]] = r["order"]
                lag.append(seen - r["atMs"])
        data = self.server.api(self.snapshot, token)
        assert data["wallets"] == wallets and data["accountStream"]["cursor"] == cursor
        with closing(sqlite3.connect(self.server.db)) as db:
            wanted = {
                str(seq): oid
                for seq, oid in db.execute(
                    "SELECT f.seq,o.id FROM orders o JOIN fills f ON f.buy=o.id WHERE o.uid=?",
                    (uid,),
                )
            }
        if self.notices:
            path = "/notices?lane=trades&unread=true&limit=50"
            rows = {}
            before = top = None
            while True:
                r = self.server.api(
                    path + ("&before=" + before if before else ""), token
                )
                assert r["owner"] == uid
                for entry in r["items"]:
                    item = entry["item"]
                    assert (
                        not entry["read"]
                        and item["seq"] not in rows
                        and entry["key"] == item["seq"] + ":buy"
                    )
                    rows[item["seq"]] = item["order"]
                    top = top or entry["key"]
                before = r["next"]
                if not before:
                    break
            assert rows == wanted
            result = self.server.api(
                "/notices/read",
                token,
                dict(owner=uid, lane="trades", key=top, through=True),
            )
            assert (
                not result["summary"]["trades"]["unread"]
                and result["summary"]["funds"]["unread"]
            )
            assert not self.server.api(path, token)["items"]
        assert by_seq == wanted
        return updates, lag

    def report(self, jobs):
        totals = [job.result() for job in jobs]
        lags = [ms for _, rows in totals for ms in rows]
        return dict(
            privateSubscribers=len(totals),
            privateDeliveries=sum(n for n, _ in totals),
            verifiedOwnFills=len(lags),
            privateEventMs=stats(lags),
            privateDifferences=0,
            verifiedTradeNotices=len(lags) if self.notices else 0,
        )
