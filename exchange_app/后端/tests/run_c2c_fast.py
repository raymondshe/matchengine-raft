"""Private-chain funding, six genuine ten-minute C2C negotiations, bond indemnity and encrypted recovery."""

from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
from urllib.request import urlopen
from urllib.error import HTTPError
import argparse
import json
import sqlite3
import time
import uuid
import fixture
from fast_guarantee_fixture import RAILS, listing, open_appeal, settle
from run_insurance_settlements import FundedExchange
from test_ledger_recovery import command


def run(upgrade_from=None):
    target = fixture.BIN
    if upgrade_from:
        fixture.BIN = Path(upgrade_from)
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=8)
        f, c = e.f, e.case
        merchant, mid, _ = c.user("fast-guarantee-shop")
        e.deposit(merchant, 200)
        f.cmd(merchant, "merchant_apply")
        f.cmd(
            e.admin,
            "merchant_review",
            target=mid,
            decision="approved",
            required="100",
            reason="本地快速交易担保",
        )
        f.cmd(merchant, "merchant_pledge", quantity="100")
        cases = []
        for side in ("sell", "buy"):
            ad = listing(f, merchant, side, "80" if side == "sell" else "50")
            for rail in RAILS:
                peer, pid, _ = c.user("fast-counterparty")
                if side == "buy":
                    e.deposit(peer, 10)
                quantity = "71" if not cases else "2"
                order, review, photo = open_appeal(c, merchant, peer, ad, side, rail, quantity)
                cases.append((side, order, review, photo, peer, pid, quantity))
        with closing(sqlite3.connect(f.db)) as db:
            due = db.execute("SELECT MAX(reply_due_ms) FROM c2c_reviews").fetchone()[0]
        if upgrade_from:
            try:
                with urlopen(f.base + "/api/c2c/fast", timeout=5) as response:
                    raise AssertionError(f"unexpected legacy response {response.status}")
            except HTTPError as error:
                with error:
                    assert error.code == 404
            f.stop()
            fixture.BIN = target
            f.start()
        early = f.api("/c2c/orders/" + cases[0][1] + "/fast", merchant)["offer"]
        assert early["available"] is False
        print(
            json.dumps(
                {
                    "disputed": len(cases),
                    "replyDueMs": due,
                    "escrowedUSDT": "81",
                    "bond": "100",
                    "migrated": bool(upgrade_from),
                }
            ),
            flush=True,
        )
        while time.time() * 1000 < due:
            time.sleep(min(15, max(0.05, (due - time.time() * 1000) / 1000)))
        supplements = []
        for side, order, review, photo, peer, pid, quantity in cases:
            quote = f.api("/c2c/orders/" + order + "/fast", merchant)["offer"]
            if quote["topup"]:
                nonce = uuid.uuid4().hex
                receipt = f.api("/command", merchant, quote["topup"], nonce)
                assert f.api("/command", merchant, quote["topup"], nonce) == receipt
                assert f.api("/c2c/orders/" + order, peer)["state"] == "disputed"
                supplements.append(receipt["quantity"])
            hold = settle(f, merchant, order, photo)
            assert hold["held"] == quantity and hold["dueMs"] - hold["startedMs"] == 259200000
            assert f.api("/c2c/orders/" + order, peer)["fastGuarantee"] == hold
            if side == "buy":
                assert f.api("/c2c/reviews/" + review + "/evidence/" + photo, peer)["mime"] == "image/jpeg"
                assert c.wallet(peer) == 8
        assert supplements == ["1.25"]
        assert c.wallet(merchant, "merchant_bond", field="held") == Decimal("101.25")
        assert len(f.api("/c2c/fast?state=open", merchant)["items"]) == 6
        f.cmd(merchant, "merchant_exit", want=422)
        side, order, review, _, peer, pid, _ = cases[1]
        case = f.cmd(
            peer,
            "c2c_after_sale",
            id=order,
            issue="paid_after_cancel",
            reason="确认支付成功，请核查本单保证金。",
        )["review"]
        support = f.api("/login", data=f.staff["客服坐席"])["token"]
        f.cmd(support, "c2c_review_room", review=case, party="buyer")
        claim = f.cmd(
            support,
            "bond_propose",
            order=order,
            review=case,
            disposition="bond_only",
            quantity="2",
            reason="原单付款证据复核",
        )["id"]
        f.cmd(e.admin, "bond_review", id=claim, decision="approved", reason="独立复核保障款")
        paid = f.api("/c2c/orders/" + order, peer)["fastGuarantee"]
        assert (paid["paid"], paid["held"], paid["state"], c.wallet(peer)) == (
            "2",
            "0",
            "compensated",
            Decimal(2),
        )
        assert c.wallet(merchant, "merchant_bond", field="held") == Decimal("99.25")
        assert c.me(merchant)["bond"]["fastHeld"] == "79"
        f.stop()
        f.start()
        summary = command(f, "audit-c2c")["summary"]
        assert summary["fastGuarantees"] == 6 and summary["mismatches"] == 0, summary
        key = f.path / "fast-recovery.key"
        destination = command(f, "ledger-recovery-key", key)["recipient"]
        pin = command(f, "ledger-backup-authority")["authority"]
        archive, inspect = f.path / "encrypted", f.path / "isolated-review"
        command(f, "backup-ledger", destination, archive)
        assert command(f, "restore-ledger", archive, pin, key, inspect)["mismatches"] == 0
        restored = command(f, "audit-c2c", db=inspect / "exchange.sqlite3")["summary"]
        assert restored.pop("asOfMs") >= summary.pop("asOfMs") and restored == summary
        c.tearDown()
        print(
            json.dumps(
                {
                    "rails": 3,
                    "fastRelease": 3,
                    "fastCancel": 3,
                    "compensatedUSDT": "2",
                    "orderSupplementUSDT": "1.25",
                    "bondLeft": "99.25",
                    "remainingGuarantees": "79 USDT",
                    "walletDifferences": 0,
                    "encryptedRestore": True,
                }
            )
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--upgrade-from")
    run(p.parse_args().upgrade_from)
