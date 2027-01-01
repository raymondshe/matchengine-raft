"""Settle a C2C-funded attached exit across two lots, replay the command and restore its private receipts."""

from contextlib import ExitStack, closing
from decimal import Decimal
import json
import sqlite3
import uuid

from run_convert import fund_customer
from run_insurance_settlements import FundedExchange
from test_email_security import new_device
from test_ledger_recovery import command


def run_case(leg, observed, execution):
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=5)
        f, c = e.f, e.case
        customer, owner, credentials = fund_customer(e)
        short, _, _ = e.trader("entry-seller", 200)
        liquidity, _, _ = e.trader("entry-liquidity", 200)
        c.move(customer, "futures", 60)
        e.order(customer, "buy", ".3", 100)
        e.order(short, "sell", ".3", 100)
        e.order(short, "sell", ".2", 100)
        body = dict(
            venue="perp",
            symbol="SOL",
            type="limit",
            side="buy",
            price="100",
            leverage=5,
            quantity="0.5",
            entryExit={"workingType": "mark", "takeProfit": "105", "stopLoss": "95"},
        )
        nonce = uuid.uuid4().hex
        orig = f.cmd(customer, "perp_entry_order", nonce=nonce, **body)
        oid = orig["id"]
        assert (orig["filled"], orig["entryExit"]["state"]) == ("0.2", "armed")
        f.cmd(customer, "cancel_order", id=oid)
        f.stop()
        f.start()
        assert f.cmd(customer, "perp_entry_order", nonce=nonce, **body) == orig
        device = new_device()
        assert f.api("/login", data=credentials, device=device) == {"step": "verify_device"}
        proof = f.email_proof("device", credentials, device)
        token = f.api("/login", data={**credentials, **proof}, device=device)["token"]

        def private_read(path):
            return f.api(path, token, device=device)

        assert private_read("/auth/session") == {"owner": owner, "role": "customer", "frozen": False}
        request = {"kind": "perp_entry_order", **body}
        f.api("/command", customer, request, nonce, want=401)
        f.api("/orders/receipt?order=" + oid, customer, want=401)
        assert f.api("/command", token, request, nonce, device=device) == orig
        e.order(liquidity, "buy", ".5", execution)
        e.mark(observed)
        row = private_read("/orders/receipt?order=" + oid)["detail"]["entryExit"]
        (a,) = row["attempts"]
        assert (a["leg"], a["price"], a["filled"], a["children"]) == (
            leg,
            observed,
            "0.5",
            2,
        )
        children = private_read("/positions/entry-exits?id=" + oid + "&leg=" + leg)["items"]
        assert len(children) == 2
        for item in children:
            receipt = private_read("/orders/receipt?order=" + item["order"])
            assert (
                receipt["detail"]["intent"] == "close"
                and receipt["items"][0]["price"] == execution
            )
        expected_profit = (Decimal(execution) - Decimal("100")) * Decimal("0.5")
        assert sum(
            Decimal(x["realizedPnl"])
            for x in private_read("/positions/settlements")["items"]
        ) == expected_profit
        wallet, = (w for w in private_read("/me")["wallets"] if w["wallet"] == "futures" and w["asset"] == "USDT")
        assert (Decimal(wallet["free"]), Decimal(wallet["held"])) == (Decimal("60") + expected_profit, 0)
        report = command(f, "audit-entry-exits")
        assert (
            report["plans"],
            report["attempts"],
            report["children"],
            report["mismatches"],
        ) == (1, 1, 2, 0)
        key = f.path / "entry.agekey"
        recipient = command(f, "ledger-recovery-key", key)["recipient"]
        pin = command(f, "ledger-backup-authority")["authority"]
        backup, review = f.path / "encrypted", f.path / "restored"
        command(f, "backup-ledger", recipient, backup)
        assert command(f, "restore-ledger", backup, pin, key, review)["mismatches"] == 0
        clone = review / "exchange.sqlite3"
        assert command(f, "audit-entry-exits", db=clone) == report
        with (
            closing(sqlite3.connect(f.db)) as primary,
            closing(sqlite3.connect(clone)) as copied,
        ):
            for table in [
                "perp_entry_exits",
                "perp_entry_attempts",
                "perp_entry_lots",
                "movements",
                "fills",
                "commands",
            ]:
                assert (
                    primary.execute(
                        "SELECT * FROM " + table + " ORDER BY rowid"
                    ).fetchall()
                    == copied.execute(
                        "SELECT * FROM " + table + " ORDER BY rowid"
                    ).fetchall()
                )
            try:
                copied.execute("UPDATE perp_entry_attempts SET price=price+1")
            except sqlite3.IntegrityError as error:
                assert "fenced" in str(error)
                copied.rollback()
            else:
                raise AssertionError("restored review copy accepted a financial write")
            altered = f.path / "independent-audit-fixture.sqlite3"
            with closing(sqlite3.connect(altered)) as audit_fixture:
                primary.backup(audit_fixture)
                audit_fixture.execute("UPDATE perp_entry_attempts SET price=price+1")
                audit_fixture.commit()
        command(f, "audit-entry-exits", db=altered, ok=False)
        for name in (
            "audit-wallets",
            "audit-perp-closes",
            "audit-c2c",
            "audit-trade-fees",
            "audit-device-activity",
        ):
            result=command(f,name)
            assert (result["summary"] if name=="audit-c2c" else result)["mismatches"]==0, name
        c.tearDown()
        print(
            json.dumps(
                {
                    "primaryFill": orig["filled"],
                    "authorized": row["quantity"],
                    "closeFill": a["filled"],
                    "triggeredLeg": leg,
                    "observedMark": a["price"],
                    "executedPrice": execution,
                    "realizedPnl": str(expected_profit),
                    "c2cUSDT": 60,
                    "deviceReplacedBeforeTrigger": True,
                    "futuresAvailableUSDT": wallet["free"],
                    "audit": report,
                    "restored": True,
                }
            )
        )


def run():
    run_case("takeProfit", "105.01345678", "104.99")
    run_case("stopLoss", "94.98654321", "95.01")


if __name__ == "__main__":
    run()
