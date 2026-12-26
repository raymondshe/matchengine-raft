"""Upgrade a funded ledger, exercise two authentication nodes and wait for actual expiry."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from pathlib import Path
import argparse
import json
import secrets
import sqlite3
import time

import fixture
from run_account_protection import prepare
from run_device_activity import finances
from run_insurance_settlements import FundedExchange
from test_auth_admission import leave_time_for_batch, limited_response
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def counters(path):
    with closing(sqlite3.connect(path)) as db:
        return db.execute("SELECT scope,subject,period,used FROM auth_request_windows ORDER BY scope,subject").fetchall()


def main(previous):
    current = fixture.BIN
    with ExitStack() as stack:
        stack.callback(setattr, fixture, "BIN", current)
        if previous:
            fixture.BIN = previous.resolve(strict=True)
        exchange = FundedExchange(stack)
        f, case = exchange.f, exchange.case
        merchant, uid, credentials, buyer, escrow = prepare(exchange)
        alternate = secrets.token_hex(32)
        proof = f.email_proof("device", {**credentials, "deviceLabel":"备用工作手机"}, alternate)
        original = finances(f.db)
        f.stop()
        fixture.BIN = current
        f.start()
        assert finances(f.db) == original
        leave_time_for_batch(25)
        with second_service(f) as peer:
            def request(i):
                return (f,peer)[i%2].api("/login", data=credentials, device=alternate, want=(200,429))
            # Seed through normal successful password verification without authorizing a device.
            with ThreadPoolExecutor(6) as pool:
                responses = list(pool.map(request, range(29)))
            admitted = sum(r.get("step") == "verify_device" for r in responses)
            assert admitted in ((25,) if previous else (24,25))
            wait = limited_response(peer, "/login", {**credentials, **proof}, alternate)
            until = wait["retryAtMs"]
            assert {r["retryAtMs"] for r in responses if "retryAtMs" in r} == {until}
            with closing(sqlite3.connect(f.db)) as db:
                assert db.execute("SELECT attempts,status FROM email_challenges WHERE id=?", (proof["challenge"],)).fetchone() == (0,"ready")
            assert finances(f.db) == original
            assert case.wallet(merchant, "merchant_bond", field="held") == 50
            assert case.wallet(merchant, "spot", field="held") == 190
            assert f.api("/c2c/orders/"+escrow, buyer)["state"] == "paid"
            f.stop()
            f.start()
            assert limited_response(f, "/login", credentials, alternate)["retryAtMs"] == until

        key, archive, target = f.path/"recipient.key", f.path/"encrypted", f.path/"review"
        recipient = command(f, "ledger-recovery-key", key)["recipient"]
        public_key = command(f, "ledger-backup-authority")["authority"]
        before_restore = counters(f.db)
        command(f, "backup-ledger", recipient, archive)
        restored = command(f, "restore-ledger", archive, public_key, key, target)
        assert restored["state"] == "review" and restored["mismatches"] == 0
        assert counters(target/"exchange.sqlite3") == before_restore
        assert finances(target/"exchange.sqlite3") == original
        f.release(merchant, escrow)
        assert case.wallet(buyer) == 10
        order = next(o["id"] for o in case.me(merchant)["orders"] if o["state"]=="open")
        f.cmd(merchant, "cancel_order", id=order)
        assert case.wallet(merchant, "spot", field="held") == 0
        final_funds = finances(f.db)

        print("Waiting for the server's UTC window to end", flush=True)
        while (remaining := until/1000-time.time()) > 0:
            time.sleep(min(remaining, 5))
        switched = f.api("/login", data={**credentials, **proof}, device=alternate)["token"]
        assert f.api("/me", switched, device=alternate)["user"]["id"] == uid
        f.api("/me", merchant, want=401)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT attempts,status FROM email_challenges WHERE id=?", (proof["challenge"],)).fetchone() == (1,"used")
        assert finances(f.db) == final_funds
        assert command(f, "audit-wallets")["mismatches"] == 0
        assert command(f, "audit-device-activity")["mismatches"] == 0
        print(json.dumps({"upgraded":bool(previous),"services":2,"credentialChecks":25,
            "resumedAtRealRollover":True,"originalProofAcceptedOnce":True,"oldSessionRevoked":True,
            "spotReserveReleasedUSDT":190,"escrowReleasedUSDT":10,"merchantBondUSDT":50,
            "restored":"review","mismatches":0}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--upgrade-from", type=Path)
    main(parser.parse_args().upgrade_from)
