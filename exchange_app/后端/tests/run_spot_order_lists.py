"""Trace privately funded C2C purchases through real matching and a signed local EVM withdrawal."""

from contextlib import ExitStack
from decimal import Decimal
import json
import re
import time
import uuid

from run_evm_withdrawals import PayoutLab
from test_c2c_express import ExpressCase
from test_c2c_payees import change, ref, save
from test_spot_order_lists import pending


def fund_from_chain(case, node, token, asset, amount):
    address = "0x" + uuid.uuid4().hex + "ab" * 4
    case.f.cli("add-address", "ERC20", address)
    assert case.f.cmd(token, "address", network="ERC20")["address"].lower() == address
    last = int(node.call("eth_getBlockByNumber", "latest", False)["timestamp"], 16)
    node.call("evm_setNextBlockTimestamp", max(last + 1, int(time.time())))
    tx = node.send_asset(asset, address, amount)
    node.finalize()
    assert int(node.call("eth_getTransactionReceipt", tx)["status"], 16) == 1
    case.f.verify(token, "ERC20", tx)
    assert case.wallet(token, asset=asset) == Decimal(amount)


def buy_from_merchant(case, merchant, merchant_id, buyer):
    f = case.f
    f.cmd(merchant, "merchant_apply")
    f.cmd(
        case.admin,
        "merchant_review",
        target=merchant_id,
        decision="approved",
        required="100",
        reason="隔离联调担保",
    )
    f.cmd(merchant, "merchant_pledge", quantity="100")
    fields = {
        "alipay": {"account": "fixture-shop", "qr": "https://qr.alipay.com/SampleTestA"},
        "wechat": {"qr": "wxp://Fixture-Wechat"},
        "bank": {"bank": "测试银行", "account": "1111 0000 1234"},
    }
    methods = {rail: ref(save(f, merchant, change(rail, fields=data))) for rail, data in fields.items()}
    remarks = "请按本单选择的通道付款。\n商家按实收金额核对。"
    greeting = "已接单，付款后请在本单确认。"
    ad = f.cmd(
        merchant,
        "c2c_publish_ad",
        remarks=remarks,
        autoReply=greeting,
        side="sell",
        price="7.10",
        quantity="300",
        minimum="1",
        maximum="100",
        methods=list(methods),
        payMethods=methods,
    )["id"]
    for count, rail in enumerate(methods, start=1):
        book = f.api("/c2c/market?side=buy&channel=" + rail)
        assert any(row["id"] == ad for row in book["items"])
        quote = case.preview(buyer, "710", unit="CNY", rail=rail)
        assert (quote["ad"], quote["quantity"], Decimal(quote["fiat"])) == (ad, "100", Decimal(710))
        assert quote["remarks"] == remarks and "autoReply" not in quote
        nonce = uuid.uuid4().hex
        placed = case.place(buyer, quote, nonce=nonce, remarks=remarks)
        assert case.place(buyer, quote, nonce=nonce, remarks=remarks) == placed
        order = placed["id"]
        assert case.read(buyer, order)["remarks"] == remarks
        first, = f.api("/c2c/messages?order=" + order, buyer)["items"]
        assert first["body"] == greeting and first["automatic"] and not first["mine"]
        statement = "LOCAL-" + rail.upper() + "-100"
        f.cmd(buyer, "p2p_step", id=order, step="paid", payerReference=statement)
        received = case.read(merchant, order)["created"]
        f.cmd(
            merchant,
            "c2c_record_incoming",
            id=order,
            revision=0,
            channel=rail,
            amount="710",
            reference=statement,
            received=received,
            checked=True,
            source="manual",
        )
        nonce = uuid.uuid4().hex
        proof = f.release_proof(merchant, order, nonce)
        release = dict(id=order, step="release", verification=proof, nonce=nonce)
        receipt = f.cmd(merchant, "p2p_step", **release)
        assert f.cmd(merchant, "p2p_step", **release) == receipt
        assert case.read(buyer, order)["incoming"]["active"]["usedForRelease"]
        assert case.wallet(buyer) == count * 100
    assert case.wallet(merchant, "merchant_bond", field="held") == 100
    summary = case.audit()["summary"]
    assert (summary["reviewedMerchantTerms"], summary["merchantGreetings"]) == (3, 3)
    assert (summary["incomingReleases"], summary["paymentMethodDifferences"], summary["mismatches"]) == (
        3,
        0,
        0,
    )


def settle_orders(case, buyer, maker, merchant):
    f = case.f
    case.move(buyer, "spot", 300)
    case.move(merchant, "spot", 250)
    case.move(maker, "spot", 1, "ETH")
    body = dict(
        kind="spot_order_list",
        venue="spot",
        wallet="spot",
        symbol="ETH",
        side="buy",
        type="limit",
        price="2000",
        quantity=".12",
        followUp=pending("proceeds"),
    )
    nonce = uuid.uuid4().hex
    placed = f.api("/command", buyer, body, nonce)
    path = "/spot/order-lists?id=" + placed["id"]
    case.order(maker, "sell", ".04", 2000)
    row=f.api(path, buyer)["items"][0]
    assert (row["state"], row["proceeds"]["held"]) == ("waiting", "0.04")
    assert case.wallet(buyer, "spot", "ETH") == 0
    case.move(buyer,"funding",".0001","ETH","spot",want=422)
    cut=dict(kind='reduce_spot_list',id=placed['id'],leg='working',remaining='.06',expected=row['reductionTerms'])
    cut_key=uuid.uuid4().hex
    resized=f.api('/command',buyer,cut,cut_key)
    assert (resized['released'],resized['asset'],resized['before']['lockedProceeds'])==('40','USDT','0.04')
    assert case.wallet(buyer,'spot','USDT','held')==120
    f.stop()
    f.start()
    assert f.api("/spot/conditions/receipt",buyer,cut,cut_key)["item"]==resized
    case.order(maker, "sell", ".06", 2000)
    assert f.api("/orders/receipt", buyer, body, nonce)["item"] == placed
    plan = f.api(path, buyer)["items"][0]["plan"]
    terms = f.api("/spot/conditions?id=" + plan, buyer)["items"][0]["reductionTerms"]
    reduction = f.cmd(buyer, "reduce_spot_condition", id=plan, remaining=".08", expected=terms)
    assert reduction["released"] == "0.02"
    case.order(merchant, "buy", ".09", 1890)
    case.order(maker, "sell", ".01", 1890)
    row = f.api(path, buyer)["items"][0]
    assert row["proceeds"]["assigned"]=="0.1" and row["proceeds"]["returned"]=="0"
    assert (row["state"], row["winner"], row["actual"], row["child"]["filled"]) == (
        "filled",
        "stopLoss",
        "0.1",
        "0.08",
    )
    assert case.wallet(buyer, "spot") == Decimal("251.2")
    assert case.wallet(buyer, "spot", "ETH") == Decimal(".02")
    assert case.wallet(buyer, "spot", "ETH", "held") == 0


def withdraw_remainder(case, lab, buyer):
    f = case.f
    case.move(buyer, "funding", ".02", "ETH", source="spot")
    before = lab.eth.received("ETH")
    details = dict(network="ERC20", asset="ETH", amount="0.019", fee="0.001", address=lab.eth.dest)
    q = f.api("/withdrawals/challenge", buyer, details, uuid.uuid4().hex)
    letter = (f.path / "mailbox" / (q["challenge"] + ".eml")).read_text()
    path = "/withdrawals/" + q["item"]["id"]
    f.api(
        path + "/confirm",
        buyer,
        dict(challenge=q["challenge"], code=re.search(r"验证码 (\d{8})", letter).group(1)),
    )
    package = f.api(path + "/prepare", case.admin, dict(action="approve", revision=0))
    signed = lab.sign(package)
    assert f.api(path + "/signed", case.admin, signed)["txHash"] == signed["txHash"]
    lab.mine_payout("ETH", signed["txHash"])
    case.wait_for(lambda: f.api(path, buyer)["item"]["state"] == "done", 20)
    assert lab.eth.received("ETH") - before == 19 * 10**15
    assert case.wallet(buyer, "funding", "ETH") == 0
    assert case.wallet(buyer, "funding", "ETH", "held") == 0


def main():
    case = ExpressCase()
    case.setUp()
    with ExitStack() as stack:
        stack.callback(case.doCleanups)
        lab = PayoutLab(case.f)
        stack.callback(lab.close)
        merchant, merchant_id, _ = case.user("list-merchant")
        buyer, _, _ = case.user("list-buyer")
        maker, _, _ = case.user("list-maker")
        fund_from_chain(case, lab.eth, merchant, "USDT", 1000)
        fund_from_chain(case, lab.eth, maker, "ETH", 1)
        buy_from_merchant(case, merchant, merchant_id, buyer)
        settle_orders(case, buyer, maker, merchant)
        withdraw_remainder(case, lab, buyer)
        for domain in (
            "audit-wallets",
            "audit-c2c",
            "audit-trade-fees",
            "audit-spot-lists",
            "audit-withdrawals",
        ):
            case.f.cli(domain)
        case.tearDown()
        print(
            json.dumps(
                dict(
                    rails=["alipay", "wechat", "bank"],
                    bondUSDT=100,
                    releasedUSDT=300,
                    spotUSDT="251.2",
                    workingCutReleaseUSDT="40",
                    stoppedETH="0.08",
                    recipientETH="0.019",
                    withdrawalFeeETH="0.001",
                    mismatches=0,
                )
            )
        )


if __name__ == "__main__":
    main()
