"""Reopen an older Beijing CSV and finish requests on both sides of a signed handoff."""

import argparse
import os
import sqlite3
import uuid
from contextlib import ExitStack, closing
from datetime import datetime, timedelta
from pathlib import Path
from unittest.mock import patch
from urllib.request import Request, urlopen


def run(previous, current):
    os.environ["EXCHANGE_TEST_SERVER"] = str(current)
    import fixture
    from run_ledger_recovery import handoff, keys, wait_for
    from statement_fixture import decode_statement
    from test_platform import PlatformCase

    with ExitStack() as stack:
        with patch.object(fixture, "BIN", previous):
            f = stack.enter_context(fixture.Instance())
        case = PlatformCase()
        case.f = f

        def raw(id_):
            path = "/statements/" + id_ + "/file"
            req = Request(
                f.base + "/api" + path,
                headers=f.request_headers(path, "GET", token=user),
            )
            with urlopen(req, timeout=8) as result:
                return result.read()

        def history():
            return f.api("/statements", user)

        def hold():
            with closing(sqlite3.connect(f.db)) as db, db:
                db.execute(
                    "CREATE TRIGGER pause_for_upgrade AFTER INSERT ON account_statements BEGIN UPDATE account_statements SET next_ms=next_ms+600000 WHERE seq=NEW.seq; END"
                )

        def release():
            with closing(sqlite3.connect(f.db)) as db, db:
                db.execute("DROP TRIGGER pause_for_upgrade")
                db.execute(
                    "UPDATE account_statements SET next_ms=0 WHERE state='generating'"
                )

        with patch.object(fixture, "BIN", previous):
            user, _, _ = case.user("zone-upgrade")
            case.credit(user, 125)
            case.move(user, "spot", 25)
            day = history()["today"]
            base = {
                "kind": "ledger",
                "asset": "USDT",
                "startDate": (datetime.fromisoformat(day) - timedelta(days=2))
                .date()
                .isoformat(),
                "endDate": day,
                "notifyEmail": False,
            }
            nonce = uuid.uuid4().hex
            ready = f.api("/statements", user, base, nonce)["item"]["id"]
            wait_for(lambda: history()["items"][0]["state"] == "ready")
            previous_bytes = raw(ready)
            ticket = f.cmd(
                user,
                "ticket",
                receipt={"type": "statement", "id": ready},
                body="请核对原始导出",
            )["id"]
            hold()
            pending = f.api(
                "/statements", user, {**base, "account": "spot"}, uuid.uuid4().hex
            )["item"]["id"]
            f.stop()
        release()
        f.start()
        for t in base, {**base, "zone": "UTC+8"}:
            assert f.api("/statements", user, t, nonce)["item"]["id"] == ready
        assert previous_bytes == raw(ready)
        wait_for(lambda: all(r["state"] == "ready" for r in history()["items"]))
        assert history()["used"] == 2
        assert len(decode_statement(raw(pending))) == 1
        assert len(decode_statement(raw(ready))) == 3
        assert "时间(UTC+8)" in decode_statement(raw(pending))[0]
        utc = {**base, "endDate": history()["utcToday"], "zone": "UTC"}
        f.api("/statements", user, utc, nonce, want=422)
        hold()
        recent = f.api("/statements", user, utc, uuid.uuid4().hex)["item"]["id"]
        secure = keys(f)
        f.stop()
        release()
        handoff(f, *secure)
        wait_for(lambda: all(r["state"] == "ready" for r in history()["items"]))
        assert previous_bytes == raw(ready) and history()["used"] == 3
        old = decode_statement(previous_bytes)
        new = decode_statement(raw(recent))
        assert len(old) == len(new)
        for a, b in zip(old, new, strict=True):
            t1 = datetime.fromisoformat(a.pop("时间(UTC+8)"))
            t2 = datetime.fromisoformat(b.pop("时间(UTC)"))
            assert t1 - t2 == timedelta(hours=8) and a == b
        assert (
            f.api("/tickets/" + ticket + "/messages", user)["caseReceipt"]["current"][
                "statement"
            ]["rows"]
            == "3"
        )
        f.cli("audit-support")
        f.cli("audit-wallets")
        print(
            "Legacy CSV byte-identical after retry, upgrade and signed migration. Queued Beijing and UTC exports reconciled. Requests used: 3."
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(strict=True), args.current.resolve(strict=True))
