"""Upgrade an earlier withdrawal ledger, hand it off and reconcile a whitelisted ERC-20 payment."""

import argparse
import json
import re
import sqlite3
import subprocess
from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path

import fixture
from test_c2c_payees import change as payee_terms, email_code as payee_proof
from run_evm_withdrawals import PayoutLab
from run_ledger_recovery import handoff
from test_platform import PlatformCase
from withdrawal_book_fixture import BASE, change, entry, operation, settings


def main(previous):
    current = fixture.BIN
    with ExitStack() as stack:
        stack.callback(setattr, fixture, "BIN", current)
        fixture.BIN = previous
        f = stack.enter_context(fixture.Instance())
        lab = PayoutLab(f)
        stack.callback(lab.close)
        case = PlatformCase()
        case.f = f
        admin = f.api("/login", data=f.staff["平台管理员"])["token"]

        def run(binary, *args, db=None):
            result = subprocess.run(
                [binary, *map(str, args)],
                env={**f.env, "EXCHANGE_DB": str(db or f.db)},
                capture_output=True,
                text=True,
                timeout=60,
            )
            assert result.returncode == 0, (args[0], result.stderr[-200:])
            return json.loads(result.stdout.splitlines()[-1])

        def fund(label):
            customer, uid, _ = case.user(label)
            addr = "0x" + operation() + "1a" * 4
            f.cli("add-address", "ERC20", addr)
            assert f.cmd(customer, "address", network="ERC20")["address"] == addr
            tx = lab.eth.send_asset("USDT", addr, 80)
            lab.eth.finalize()
            f.verify(customer, "ERC20", tx)
            assert case.wallet(customer) == 80
            return customer, uid

        def freeze(t):
            terms = dict(
                network="ERC20",
                asset="USDT",
                amount="12.345678",
                fee="0.5",
                address=lab.eth.dest,
            )
            q = f.api("/withdrawals/challenge", t, terms, operation())
            raw = (f.path / "mailbox" / (q["challenge"] + ".eml")).read_text()
            code = re.search(r"验证码 (\d{8})", raw)[1]
            return f.api(
                "/withdrawals/" + q["item"]["id"] + "/confirm",
                t,
                {"challenge": q["challenge"], "code": code},
            )

        old, _ = fund("legacy-withdrawal")
        # An email already delivered for a C2C payee on the older executable
        # remains bound to exactly the same device and payment details.
        pending_payee = payee_terms(
            "bank",
            fields=dict(label="测试收款", bank="测试银行", account="1234 5678-9012"),
        )
        payee_nonce = operation()
        bank_code = payee_proof(f, old, pending_payee, payee_nonce)
        historical = freeze(old)
        old_path = "/withdrawals/" + historical["id"]
        key = f.path / "address-recovery-key"
        recipient = run(previous, "ledger-recovery-key", key)["recipient"]
        pin = run(previous, "ledger-backup-authority")["authority"]
        with closing(sqlite3.connect(f.db)) as legacy:
            assert not legacy.execute(
                "SELECT 1 FROM sqlite_schema WHERE name='withdrawal_book_epoch'"
            ).fetchone()
        bundle = f.path / "legacy-withdrawals"
        review = f.path / "legacy-review"
        run(previous, "backup-ledger", recipient, bundle)
        restored = run(current, "restore-ledger", bundle, pin, key, review)
        assert restored["state"] == "review" and restored["mismatches"] == 0
        audit = run(current, "audit-withdrawals", db=review / "exchange.sqlite3")
        assert audit["mismatches"] == audit["addressReceipts"] == 0
        f.stop()
        fixture.BIN = current
        f.start()
        assert (
            f.api(old_path, old)["item"] == historical
            and "addressAuthorization" not in historical
        )
        bank_receipt = f.api(
            "/command", old, {**pending_payee, "verification": bank_code}, payee_nonce
        )
        assert (
            bank_receipt["id"] == pending_payee["id"] and bank_receipt["revision"] == 1
        )
        change(f, old, settings(0, True, 24))
        f.api(
            old_path + "/prepare", admin, dict(action="approve", revision=0), want=422
        )
        f.api(old_path + "/decision", old, dict(action="cancel"))
        assert case.wallet(old) == 80

        buyer, uid = fund("allowlisted-withdrawal")
        a = dict(
            action="add",
            revision=0,
            entry=entry(lab.eth.dest, label="已确认冷钱包", asset="*"),
        )
        n = operation()
        saved = change(f, buyer, a, n)
        eid = saved["entry"]["id"]
        change(f, buyer, settings(1, True))
        r = freeze(buyer)
        path = "/withdrawals/" + r["id"]
        receipt = r["addressAuthorization"]
        assert (
            receipt["enabled"]
            and receipt["revision"] == 2
            and receipt["entry"] == eid
            and receipt["assetScope"] == "*"
        )
        change(
            f,
            buyer,
            dict(
                action="edit",
                revision=2,
                id=eid,
                entry=entry(lab.eth.dest, asset="*", label="改名冷钱包"),
            ),
        )
        assert f.api(path, buyer)["item"]["addressAuthorization"] == receipt
        pkg = f.api(path + "/prepare", admin, dict(action="approve", revision=0))
        signed = lab.sign(pkg)
        before = lab.eth.received("USDT")
        f.stop()
        handoff(f, key, recipient, pin)
        assert f.api(BASE + "/receipt", buyer, a, n)["item"] == saved
        assert f.api(path, buyer)["item"]["addressAuthorization"] == receipt
        for _ in range(2):
            assert f.api(path + "/signed", admin, signed)["txHash"] == signed["txHash"]
        case.wait_for(
            lambda: lab.eth.call("eth_getTransactionReceipt", signed["txHash"]), 20
        )
        change(f, buyer, dict(action="remove", revision=3, id=eid))
        lab.mine_payout("USDT", signed["txHash"])
        case.wait_for(lambda: f.api(path, buyer)["item"]["state"] == "done", 20)
        assert lab.eth.received("USDT") - before == 12345678
        assert (
            case.wallet(buyer) == Decimal("67.154322")
            and case.wallet(buyer, "withdrawal", field="held") == 0
        )
        assert f.api(path, buyer)["item"]["addressAuthorization"] == receipt
        assert f.api(BASE, buyer)["items"] == []
        reconciliation = f.api("/withdrawals/reconciliation", admin)["summary"]
        assert (
            reconciliation["mismatches"] == reconciliation["addressDifferences"] == 0
            and reconciliation["addressReceipts"] == 1
        )
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT COUNT(*) FROM withdrawal_book_changes WHERE uid=?", (uid,)
            ).fetchone() == (4,)
            assert not db.execute("PRAGMA foreign_key_check").fetchall()
        f.cli("audit-wallets")
        case.tearDown()
        print(
            json.dumps(
                dict(
                    upgradedHistorical=1,
                    existingC2cBankCodeAccepted=1,
                    signedRestores=2,
                    olderEmptyWhitelistBlocked=True,
                    confirmedAddressRevision=2,
                    postHandoffSignedSubmissions=2,
                    recipientUsdtBaseUnits=12345678,
                    customerFreeUsdt=str(case.wallet(buyer)),
                    finalizedAfterRemoval=True,
                    ledgerDifferences=0,
                )
            )
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("previous", type=Path)
    main(p.parse_args().previous.resolve())
