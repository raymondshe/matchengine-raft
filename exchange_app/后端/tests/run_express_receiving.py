"""Fund genuine escrow on a private EVM node, upgrade, and recover both generations of express receipts."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch
import argparse
import json
import sqlite3
import uuid

from run_insurance_settlements import FundedExchange
from test_c2c_ads import AdHelpers
from test_c2c_express_receiving import draft, fields, held_state, quote
from test_c2c_incoming import second_service
from test_c2c_payees import change, ref, save
from test_email_security import new_device
from test_ledger_recovery import command


def trade_after_checkout(exchange, buyer, owner, credentials, c2c_order):
    """Trade the funds that crossed escrow, and verify ownership across a device change."""
    f = exchange.f
    maker, _, _ = exchange.trader("联调合约对手", 120)
    starting_balance = exchange.case.wallet(buyer, "futures")
    original_receipt = f.api("/c2c/orders/" + c2c_order, buyer)

    def provide(side, quantity, price):
        return exchange.case.order(maker, side, quantity, price, venue="perp", sym="SOL", leverage=2)

    terms = dict(
        kind="perp_entry_order",
        venue="perp",
        symbol="SOL",
        type="limit",
        side="buy",
        price="100",
        leverage=5,
        quantity="0.3",
        entryExit=dict(workingType="mark", takeProfit="105", stopLoss="95"),
    )
    provide("sell", "0.3", 100)
    number = uuid.uuid4().hex
    first = f.api("/command", buyer, terms, number)
    assert first["filled"] == "0.3"

    device = new_device()
    assert f.api("/login", data=credentials, device=device) == {"step": "verify_device"}
    proof = f.email_proof("device", credentials, device)
    token = f.api("/login", data={**credentials, **proof}, device=device)["token"]

    def read(path):
        return f.api(path, token, device=device)

    def submit(body, nonce=None):
        return f.api("/command", token, body, nonce or uuid.uuid4().hex, device=device)

    f.api("/c2c/orders/" + c2c_order, buyer, want=401)
    f.api("/command", buyer, terms, number, want=401)
    assert read("/auth/session")["owner"] == owner
    assert submit(terms, number) == first
    receipt = read("/c2c/orders/" + c2c_order)
    assert receipt["express"]["receiving"]["stage"] == "quote"
    assert receipt["express"]["receiving"] == original_receipt["express"]["receiving"]
    assert receipt.get("floatingPrice") == original_receipt.get("floatingPrice")
    provide("buy", "0.3", 106)
    exchange.mark(106)
    (profit,) = read("/orders/receipt?order=" + first["id"])["detail"]["entryExit"]["attempts"]
    assert (profit["leg"], profit["filled"]) == ("takeProfit", "0.3")

    exchange.mark(100)
    provide("sell", "0.2", 100)
    second = submit({**terms, "quantity": "0.2"})
    lot = read("/positions/risk?symbol=SOLUSDT")["selected"]["id"]
    provide("buy", "0.1", 101)
    partial = submit(
        dict(
            kind="order",
            venue="perp",
            symbol="SOL",
            intent="close",
            contract=lot,
            side="sell",
            type="limit",
            timeInForce="IOC",
            quantity="0.1",
            price="101",
        )
    )
    part = read("/orders/receipt?order=" + partial["id"])["detail"]["closeSettlement"]
    assert (part["quantity"], part["realizedPnl"]) == ("0.1", "0.1")
    provide("buy", "0.1", 94)
    exchange.mark(94)
    (loss,) = read("/orders/receipt?order=" + second["id"])["detail"]["entryExit"]["attempts"]
    assert (loss["leg"], loss["filled"]) == ("stopLoss", "0.1")
    (wallet,) = (w for w in read("/me")["wallets"] if w["wallet"] == "futures" and w["asset"] == "USDT")
    assert (Decimal(wallet["free"]), Decimal(wallet["held"])) == (starting_balance + Decimal("1.3"), 0)
    assert sum(Decimal(row["realizedPnl"]) for row in read("/positions/settlements")["items"]) == Decimal(
        "1.3"
    )
    return wallet["free"]


def run(previous):
    with ExitStack() as stack:
        with patch("fixture.BIN", previous.resolve()), patch("test_ledger_recovery.BIN", previous.resolve()):
            e = FundedExchange(stack, capacity=5)
            f = e.f
            c = AdHelpers()
            c.f, c.admin = f, e.admin
            merchant, mid, _ = c.user("有担保的快捷商家")
            buyer, uid, credentials = c.user("快捷买卖客户")
            address = e.deposit(merchant, 220)
            f.cmd(merchant, "merchant_apply")
            f.cmd(
                e.admin,
                "merchant_review",
                target=mid,
                decision="approved",
                required="100",
                reason="已核对隔离链入金",
            )
            f.cmd(merchant, "merchant_pledge", quantity="100")
            rails = ("bank", "alipay", "wechat")
            methods = {rail: save(f, merchant, change(rail, fields=fields(rail, 1))) for rail in rails}
            ad = f.cmd(
                merchant,
                "ad",
                side="sell",
                price="7",
                quantity="90",
                minimum="1",
                maximum="20",
                methods=list(rails),
                payMethods={k: ref(m) for k, m in methods.items()},
            )["id"]
            pending = c.preview(buyer, qty="4", rail="alipay")
            before = c.preview(buyer, qty="6", rail="bank")
            old_number = uuid.uuid4().hex
            old = c.place(buyer, before, nonce=old_number)
            f.cmd(buyer, "p2p_step", id=old["id"], step="paid", payerReference="LOCAL-" + old["id"])
            key = f.path / "restore-identity"
            recipient = command(f, "ledger-recovery-key", key)["recipient"]
            authority = command(f, "ledger-backup-authority")["authority"]
            old_backup = f.path / "previous-escrow"
            command(f, "backup-ledger", recipient, old_backup)
            rolling = stack.enter_context(second_service(f))
        f.stop()
        f.start()
        copy = f.path / "previous-review"
        assert command(f, "restore-ledger", old_backup, authority, key, copy)["mismatches"] == 0
        old_report = command(f, "audit-c2c", db=copy / "exchange.sqlite3")["summary"]
        assert (
            old_report["expressOrders"] == 1
            and old_report["expressReceivingAtQuote"] == 0
            and old_report["mismatches"] == 0
        )
        assert "receiving" not in c.read(buyer, old["id"])["express"]
        assert c.place(buyer, before, nonce=old_number) == old
        prior = held_state(f, mid, ad)
        c.place(buyer, pending, want=409)
        stale_body = dict(
            kind="p2p_order",
            ad=ad,
            quantity=pending["quantity"],
            expectedPrice=pending["price"],
            channel=pending["channel"],
            expressQuote=pending["proof"],
        )
        rolling.api("/command", buyer, stale_body, uuid.uuid4().hex, want=500)
        assert held_state(f, mid, ad) == prior
        f.release(merchant, old["id"])
        orders = []
        with second_service(f) as peer:
            for rail in rails:
                first = quote(f, buyer, "buy", rail, amount="10")
                updated = save(
                    f, merchant, change(rail, action="edit", current=methods[rail], fields=fields(rail, 2))
                )
                at = held_state(f, mid, ad)
                nonce = uuid.uuid4().hex
                peer.api("/command", buyer, draft(first), nonce, want=409)
                assert held_state(f, mid, ad) == at
                q = quote(peer, buyer, "buy", rail, amount="10")
                body = draft(q)
                with ThreadPoolExecutor(8) as pool:
                    copies = [
                        pool.submit((peer if i % 2 else f).api, "/command", buyer, body, nonce)
                        for i in range(8)
                    ]
                    ack = copies[0].result()
                    assert all(x.result() == ack for x in copies)
                order = ack["id"]
                orders.append(order)
                assert ack["expressReceiving"]["revision"] == updated["revision"] == 2
                f.cmd(buyer, "p2p_step", id=order, step="paid", payerReference="LOCAL-" + order)
                d = c.read(merchant, order)
                peer.cmd(
                    merchant,
                    "c2c_record_incoming",
                    id=order,
                    revision=0,
                    channel=rail,
                    amount="70",
                    reference="LOCAL-" + order,
                    received=d["created"],
                    checked=True,
                    source="manual",
                )
                f.release(merchant, order)
                assert peer.api("/command", buyer, body, nonce) == ack
                assert c.read(buyer, order)["express"]["receiving"] == body["expressReceiving"]
            # Sell back against a merchant bid. The customer's own saved receiving
            # method is approved before their USDT leaves their available balance.
            payee = save(f, buyer, change("bank", fields=fields("bank", 7)))
            bid = c.ad(merchant, "7.1", side="buy", stock="8", high="8", rails=("bank",))
            pay = {"payee": ref(payee)}
            q = quote(f, buyer, "sell", "bank", amount="6", **pay)
            assert q["ad"] == bid
            ack = peer.api("/command", buyer, draft(q, **pay), uuid.uuid4().hex)
            assert c.wallet(buyer) == 30 and c.wallet(buyer, field="held") == 6
            order = ack["id"]
            orders.append(order)
            f.cmd(merchant, "p2p_step", id=order, step="paid", payerReference="LOCAL-" + order)
            d = c.read(buyer, order)
            f.cmd(
                buyer,
                "c2c_record_incoming",
                id=order,
                revision=0,
                channel="bank",
                amount="42.6",
                reference="LOCAL-" + order,
                received=d["created"],
                checked=True,
                source="manual",
            )
            f.release(buyer, order)
        assert c.wallet(buyer) == 30 and c.wallet(buyer, field="held") == 0
        c.move(buyer, "futures", 30)
        assert c.wallet(buyer, "futures") == 30 and c.wallet(buyer) == 0
        assert (
            c.wallet(merchant, "merchant_bond", field="held") == 100
            and e.node.token_balance(address) == 220 * 10**6
        )
        final_balance = trade_after_checkout(e, buyer, uid, credentials, orders[-1])
        new_report = c.audit()["summary"]
        assert (
            new_report["expressOrders"],
            new_report["expressReceivingAtQuote"],
            new_report["expressReceivingAtConfirmation"],
            new_report["expressReceivingDifferences"],
            new_report["mismatches"],
        ) == (5, 4, 0, 0, 0)
        new_backup, review = f.path / "new-ledger", f.path / "new-review"
        command(f, "backup-ledger", recipient, new_backup)
        assert command(f, "restore-ledger", new_backup, authority, key, review)["mismatches"] == 0
        restored = review / "exchange.sqlite3"
        assert command(f, "audit-c2c", db=restored)["summary"]["expressReceivingAtQuote"] == 4
        assert command(f, "audit-wallets", db=restored)["mismatches"] == 0
        for check in ("audit-entry-exits", "audit-perp-closes", "audit-trade-fees"):
            assert command(f, check, db=restored)["mismatches"] == 0
        with closing(sqlite3.connect(f.db)) as live, closing(sqlite3.connect(restored)) as recovered:
            for table in (
                "c2c_express_approvals",
                "c2c_express_orders",
                "c2c_order_payees",
                "commands",
                "p2p_orders",
                "orders",
                "fills",
                "perp_entry_exits",
                "perp_entry_attempts",
                "perp_close_receipts",
                "movements",
                "wallets",
            ):
                select = "SELECT * FROM " + table + " ORDER BY 1,2"
                assert list(live.execute(select)) == list(recovered.execute(select))
            assert recovered.execute(
                "SELECT count(*) FROM sqlite_schema WHERE tbl_name='c2c_express_approvals' AND name GLOB 'ledger_write_guard_*'"
            ).fetchone() == (3,)
            assert not recovered.execute("PRAGMA foreign_key_check").fetchall()
        c.tearDown()
        print(
            json.dumps(
                dict(
                    historicalOrders=1,
                    protectedOrders=len(orders),
                    newBuyUSDT=30,
                    soldUSDT=6,
                    transferredToFuturesUSDT=30,
                    emailDeviceSwitch=True,
                    limitEntries=2,
                    takeProfitSOL="0.3",
                    manualCloseSOL="0.1",
                    stopLossSOL="0.1",
                    finalFuturesUSDT=final_balance,
                    merchantBondUSDT=100,
                    concurrentSubmissions=24,
                    staleBuyerQuotesRejected=3,
                    oldWorkerFenced=True,
                    signedRestores=2,
                    mismatches=0,
                )
            )
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    run(parser.parse_args().previous)
