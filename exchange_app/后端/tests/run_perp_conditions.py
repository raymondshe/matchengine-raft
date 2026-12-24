"""C2C-funded conditional entry, customer service, close settlement and isolated encrypted recovery."""

from contextlib import ExitStack, closing
from decimal import Decimal
import json
import sqlite3
import uuid
from run_convert import fund_customer
from run_insurance_settlements import FundedExchange
from test_ledger_recovery import command


def run():
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=5)
        f, c = e.f, e.case
        customer, uid, _ = fund_customer(e)
        seller, _, _ = e.trader("conditional-liquidity", 200)
        closing_bid, _, _ = e.trader("conditional-close", 200)
        body = dict(
            venue="perp",
            symbol="SOL",
            type="limit",
            side="buy",
            priceMatch="OPPONENT",
            leverage=5,
            quantity="0.5",
            direction="above",
            triggerPrice="102",
            workingType="mark",
            priceProtect=True,
            ruleRevision="0",
            timeInForce="GTC",
        )
        nonce = uuid.uuid4().hex
        orig = f.cmd(customer, "perp_conditional", nonce=nonce, **body)
        oid = orig["id"]
        key = {"type": "perp_condition", "id": oid}
        assert f.api("/tickets/receipt", customer, key)["current"]["state"] == "armed"
        f.api("/tickets/receipt", seller, key, want=422)
        tid = f.cmd(
            customer,
            "ticket",
            receipt=key,
            body="请协助核对条件开仓的触发价与实际成交。",
        )["id"]
        support = f.api("/login", data=f.staff["客服坐席"])["token"]

        def case():
            return f.api("/tickets/" + tid + "/messages", support)["caseReceipt"]

        assert case() is None
        f.cmd(support, "claim_ticket", id=tid)
        assert case()["initial"]["termsDigest"] == orig["conditional"]["termsDigest"]
        c.move(customer, "futures", 60)
        e.order(seller, "sell", ".1", 100)
        e.order(closing_bid, "buy", ".1", 100)
        e.order(seller, "sell", ".5", "101.5")
        f.stop()
        f.start()
        assert f.cmd(customer, "perp_conditional", nonce=nonce, **body) == orig
        e.mark("102.13572468")
        row = f.api("/perp/conditions?id=" + oid, customer)["items"][0]
        assert (
            row["state"] == "triggered"
            and row["observation"]["mark"]["price"] == "102.13572468"
        )
        assert (
            row["observation"]["contract"]["price"] == "100"
            and row["child"]["filled"] == "0.5"
        )
        receipt = f.api("/orders/receipt?order=" + row["child"]["id"], customer)
        assert (
            receipt["detail"]["conditionalId"] == oid
            and receipt["items"][0]["price"] == "101.5"
        )
        card = case()
        assert (
            card["initial"]["state"] == "armed"
            and card["current"]["state"] == "triggered"
            and card["current"]["child"] == row["child"]
        )
        f.cmd(
            support,
            "message",
            id=tid,
            body="已核对此单，标记价达到条件，按对手买卖盘实际成交 0.5 SOL。",
        )
        assert (
            f.api("/tickets/" + tid + "/messages", customer)["messages"][-1]["sender"]
            != uid
        )
        for src, sample in [
            ("venue-mark", row["observation"]["mark"]),
            ("venue-perp", row["observation"]["contract"]),
        ]:
            t = sample["atMs"] // 60000 * 60000
            bars = f.api(
                f"/klines?source={src}&symbol=SOLUSDT&interval=1m&startTime={t}&endTime={t + 59999}&limit=1"
            )
            assert bars[0][0] == t and Decimal(bars[0][2]) >= Decimal(
                sample["price"]
            ) >= Decimal(bars[0][3])
        lot = f.api("/positions/risk?symbol=SOLUSDT", customer)["selected"]["id"]
        e.order(closing_bid, "buy", ".5", 103)
        closed = c.order(
            customer,
            "sell",
            ".5",
            "103",
            sym="SOL",
            venue="perp",
            intent="close",
            contract=lot,
        )
        assert closed["filled"] == "0.5" and c.wallet(customer, "futures") == Decimal(
            "60.75"
        )
        assert (
            f.api("/positions/settlements", customer)["items"][0]["realizedPnl"]
            == "0.75"
        )
        for name in (
            "audit-wallets",
            "audit-support",
            "audit-perp-conditions",
            "audit-cancel-orders",
            "audit-trade-fees",
            "audit-perp-closes",
        ):
            assert command(f, name)["mismatches"] == 0, name
        assert command(f, "audit-c2c")["summary"]["mismatches"] == 0
        secret = f.path / "backup.key"
        recipient = command(f, "ledger-recovery-key", secret)["recipient"]
        pin = command(f, "ledger-backup-authority")["authority"]
        archive, review = f.path / "encrypted", f.path / "review"
        command(f, "backup-ledger", recipient, archive)
        assert (
            command(f, "restore-ledger", archive, pin, secret, review)["mismatches"]
            == 0
        )
        copied = review / "exchange.sqlite3"
        assert command(f, "audit-perp-conditions", db=copied) == command(
            f, "audit-perp-conditions"
        )
        altered = f.path / "independent-evidence-test.sqlite3"
        # Use an independent copy of the running test ledger for the evidence mutation.
        # Restored copies keep the platform's write fence until a deliberate cutover.
        with (
            closing(sqlite3.connect(f.db)) as source,
            closing(sqlite3.connect(altered)) as db,
        ):
            source.backup(db)
            db.execute("UPDATE perp_condition_events SET mark_price=mark_price+1")
            db.commit()
        command(f, "audit-perp-conditions", db=altered, ok=False)
        c.tearDown()
        print(
            json.dumps(
                {
                    "merchantBond": "100 USDT",
                    "c2cChannels": 3,
                    "deposit": "private EVM",
                    "signal": row["observation"]["mark"]["price"],
                    "openingFill": receipt["items"][0]["price"],
                    "quantity": "0.5",
                    "closingPnl": "0.75 USDT",
                    "supportSnapshot": True,
                    "encryptedRestore": True,
                    "mismatches": 0,
                }
            )
        )


if __name__ == "__main__":
    run()
