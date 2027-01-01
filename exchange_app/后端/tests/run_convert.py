"""Fund a merchant and dealer on a private EVM, buy through all three C2C rails, convert, and restore the signed archive."""

from contextlib import ExitStack, closing
from decimal import Decimal
import json
import sqlite3
import uuid

from run_insurance_settlements import FundedExchange
from test_ledger_recovery import command
from test_convert import PAIR


def fund_customer(e):
    f, c = e.f, e.case
    m, mid, _ = c.user("convert-shop")
    b, bid, credentials = c.user("convert-buyer")
    custody = e.deposit(m, 250)
    f.cmd(m, "merchant_apply")
    f.cmd(
        e.admin,
        "merchant_review",
        target=mid,
        decision="approved",
        required="100",
        reason="本地履约保证金",
    )
    f.cmd(m, "merchant_pledge", quantity="100")
    rails = ("bank", "alipay", "wechat")
    ad = f.cmd(
        m,
        "ad",
        side="sell",
        price="7",
        quantity="60",
        minimum="1",
        maximum="20",
        methods=list(rails),
        payAccounts={rail: "隔离账本收款说明 " + rail for rail in rails},
    )["id"]
    for rail in rails:
        order = f.cmd(b, "p2p_order", ad=ad, quantity="20", channel=rail)["id"]
        ref = "LOCAL-" + uuid.uuid4().hex[:12]
        f.cmd(b, "p2p_step", id=order, step="paid", payerReference=ref)
        receipt = f.api("/c2c/orders/" + order, m)
        f.cmd(
            m,
            "c2c_record_incoming",
            id=order,
            revision=0,
            channel=rail,
            amount="140",
            reference=ref,
            received=receipt["created"],
            checked=True,
            source="manual",
        )
        f.release(m, order)
        assert f.api("/c2c/orders/" + order, b)["state"] == "filled"
    assert c.wallet(b) == 60 and c.wallet(m, "merchant_bond", field="held") == 100
    assert e.node.token_balance(custody) == 250 * 10**6
    # The dealer funds ETH using its own public address on this same local chain.
    addr = e.deposit(e.admin, 1)
    tx = e.node.send_asset("ETH", addr, "1")
    e.node.finalize()
    f.verify(e.admin, "ERC20", tx)
    assert c.wallet(e.admin, "funding", "ETH") == 1
    return b, bid, credentials


def trade_converted_assets(e, buyer):
    """Sell converted ETH, move the actual proceeds and execute each side of a bracket."""
    f, c = e.f, e.case
    peer, _, _ = e.trader("paired-counterparty", 100)
    c.move(peer, "spot", 20, source="futures")
    c.order(peer, "buy", ".01", "2000")
    assert c.order(buyer, "sell", ".01", "2000")["filled"] == "0.01"
    assert c.wallet(buyer, "spot", "ETH") == Decimal(".0074825")
    assert c.wallet(buyer, "spot") == 20
    c.move(buyer, "futures", 20, source="spot")
    result = []
    for opening, take, stop, bid, mark, leg, pnl in (
        (100, 105, 95, 105, 105, "takeProfit", "2.5"),
        (105, 110, 100, 99, 100, "stopLoss", "-3"),
    ):
        trade = dict(sym="SOL", venue="perp", leverage=5)
        c.order(buyer, "buy", ".5", opening, **trade)
        assert c.order(peer, "sell", ".5", opening, **trade)["state"] == "filled"
        contract = f.api("/positions/risk?symbol=SOLUSDT", buyer)["selected"]["id"]
        limited = dict(execution="limit", price=str(bid), timeInForce="IOC")
        plan = f.cmd(
            buyer,
            "position_exit",
            symbol="SOL",
            contract=contract,
            sizeMode="all",
            workingType="mark",
            takeProfit={
                **(limited if leg == "takeProfit" else dict(execution="market")),
                "trigger": str(take),
            },
            stopLoss={
                **(limited if leg == "stopLoss" else dict(execution="market")),
                "trigger": str(stop),
            },
        )
        c.order(peer, "buy", ".5", bid, intent="close", contract=contract, **trade)
        e.mark(mark)

        def triggered():
            return next(
                (
                    p
                    for p in f.api("/positions/exits", buyer)["items"]
                    if p["id"] == plan["id"]
                    and p.get("order")
                    and p["order"]["state"] == "filled"
                ),
                None,
            )

        c.wait_for(triggered)
        history = triggered()
        assert history["leg"] == leg
        detail = f.api("/orders/receipt?order=" + history["order"]["id"], buyer)[
            "detail"
        ]["closeSettlement"]
        assert (detail["quantity"], detail["realizedPnl"]) == ("0.5", pnl)
        result.append(pnl)
    assert (
        c.wallet(buyer, "futures") == Decimal("19.5")
        and c.wallet(buyer, "futures", field="held") == 0
    )
    f.cli("audit-perp-closes")
    return result


def run():
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=6)
        f, c = e.f, e.case
        b, uid, _ = fund_customer(e)
        f.cmd(e.admin, "convert_inventory", direction="add", asset="ETH", quantity="1")
        q = f.api("/convert/quote", b, dict(pair=PAIR, unit="from", amount="20"))
        nonce = uuid.uuid4().hex
        body = dict(kind="convert_accept", quote=q["id"], proof=q["proof"])
        first = f.api("/command", b, body, nonce)
        passing = f.cmd(
            b,
            "convert_plan",
            mode="limit",
            pair=PAIR,
            quantity="10",
            minimum=".004",
            days=3,
        )
        future = f.cmd(
            b,
            "convert_plan",
            mode="recurring",
            pair=PAIR,
            quantity="5",
            cadence="month",
            first="now",
        )
        waiting = f.cmd(
            b,
            "convert_plan",
            mode="limit",
            pair=PAIR,
            quantity="15",
            minimum=".5",
            days=7,
        )
        assert (passing["state"], future["cycle"], waiting["state"]) == (
            "filled",
            1,
            "active",
        )
        assert c.wallet(b) == 10 and c.wallet(b, field="held") == 15
        assert c.wallet(b, "spot", "ETH") == Decimal(".01748250")
        f.stop()
        f.start()
        assert f.api("/convert/requests/receipt", b, body, nonce)["item"] == first
        assert f.api("/command", b, body, nonce) == first
        events = f.api("/convert/history", b)["items"]
        assert len({x["fill"] for x in events if x["fill"]}) == 3
        tid = f.cmd(
            b,
            "ticket",
            receipt={"type": "convert", "id": first["id"]},
            body="核对兑换到账",
        )["id"]
        support = f.api("/login", data=f.staff["客服坐席"])["token"]
        f.cmd(support, "claim_ticket", id=tid)
        assert (
            f.api("/tickets/" + tid + "/messages", support)["caseReceipt"]["current"][
                "amount"
            ]
            == "0.00999"
        )
        key = f.path / "convert.agekey"
        recipient = command(f, "ledger-recovery-key", key)["recipient"]
        pin = command(f, "ledger-backup-authority")["authority"]
        archive = f.path / "archive"
        target = f.path / "review"
        command(f, "backup-ledger", recipient, archive)
        restored = command(f, "restore-ledger", archive, pin, key, target)
        assert restored["mismatches"] == 0 and restored["state"] == "review"
        report = command(f, "audit-convert")
        assert (
            report["mismatches"] == 0 and report["fills"] == 3 and report["plans"] == 3
        )
        restored_db = target / "exchange.sqlite3"
        assert command(f, "audit-convert", db=restored_db) == report
        with (
            closing(sqlite3.connect(f.db)) as a,
            closing(sqlite3.connect(restored_db)) as clone,
        ):
            for table in (
                "convert_plans",
                "convert_fills",
                "convert_events",
                "convert_inventory_moves",
                "support_cases",
                "movements",
                "wallets",
            ):
                query = "SELECT * FROM " + table + " ORDER BY rowid"
                assert a.execute(query).fetchall() == clone.execute(query).fetchall()
        f.cmd(
            e.admin,
            "user_control",
            target=uid,
            field="frozen",
            value=True,
            reason="验证暂停待执行计划",
        )
        assert c.wallet(b) == 25 and c.wallet(b, field="held") == 0
        assert c.wallet(e.admin, "convert_inventory", "USDT") == 35
        assert c.wallet(e.admin, "convert_inventory", "ETH") == Decimal("0.98251750")
        assert command(f, "audit-convert")["mismatches"] == 0
        f.cmd(
            e.admin,
            "user_control",
            target=uid,
            field="frozen",
            value=False,
            reason="本地复核结束",
        )
        bracket = trade_converted_assets(e, b)
        c.tearDown()
        f.cli("audit-wallets")
        f.cli("audit-c2c")
        f.cli("audit-support")
        print(
            json.dumps(
                dict(
                    c2cRails=3,
                    privateChain="Anvil",
                    purchasedUSDT=60,
                    merchantBondUSDT=100,
                    convertedUSDT=35,
                    receivedETH=".01748250",
                    frozenUSDTReleased=15,
                    limitSpotETH="0.01",
                    takeProfitPnl=bracket[0],
                    stopLossPnl=bracket[1],
                    duplicateFills=0,
                    readOnlyRestore="identical",
                    mismatches=0,
                )
            )
        )


if __name__ == "__main__":
    run()
