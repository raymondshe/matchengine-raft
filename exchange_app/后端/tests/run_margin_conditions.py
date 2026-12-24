"""Fund an isolated OCO from a private EVM chain and reconcile a real execution to its chart."""

import json
import time
from contextlib import ExitStack
from decimal import Decimal
from urllib.parse import urlencode

from run_insurance_settlements import FundedExchange
from test_spot_conditions import leg

WALLET = "margin:ETH"


class MarginFlow:
    def __init__(self, stack, host=None):
        self.exchange = FundedExchange(stack, host=host)
        self.f, self.case = self.exchange.f, self.exchange.case
        self.admin = self.exchange.admin
        self.user, self.uid, self.credentials = self.case.user("conditional-trader")
        self.maker, _, _ = self.case.user("conditional-book")
        self.print_buyer, _, _ = self.case.user("conditional-trigger")
        for token, cash, eth in [
            (self.user, 260, ".25"),
            (self.maker, 1500, "1"),
            (self.print_buyer, 200, 0),
            (self.admin, 1000, ".2"),
        ]:
            address = self.exchange.deposit(token, cash)
            if eth:
                node = self.exchange.node
                previous = int(
                    node.call("eth_getBlockByNumber", "latest", False)["timestamp"], 16
                )
                node.call(
                    "evm_setNextBlockTimestamp", max(previous + 1, int(time.time()))
                )
                tx = node.send_asset("ETH", address, eth)
                node.finalize()
                assert (
                    int(node.call("eth_getTransactionReceipt", tx)["status"], 16) == 1
                )
                self.f.verify(token, "ERC20", tx)
                assert self.case.wallet(token, asset="ETH") == Decimal(eth)
        self.case.move(self.user, WALLET, 30)
        self.case.move(self.user, WALLET, ".25", "ETH")
        self.case.move(self.maker, "spot", 1500)
        self.case.move(self.maker, "spot", 1, "ETH")
        self.case.move(self.print_buyer, "spot", 200)
        self.f.cmd(self.admin, "fund_pool", asset="USDT", quantity="1000")
        self.f.cmd(self.admin, "fund_pool", asset="ETH", quantity=".2")
        self.print_trade(2000)
        self.f.cmd(self.user, "borrow", symbol="ETH", asset="ETH", quantity=".035")
        self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="spot",
            symbol="ETH",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )

    def print_trade(self, price):
        self.case.order(self.maker, "sell", ".01", price)
        self.case.order(self.print_buyer, "buy", ".01", price)

    def place(self):
        return self.f.cmd(
            self.user,
            "spot_condition",
            wallet="margin",
            symbol="ETH",
            side="buy",
            quantity=".1",
            takeProfit=leg("maker", 1950),
            stopLoss=leg("limit", 2100, 2050),
            sideEffectType="AUTO_BORROW_REPAY",
            maxBorrow="180",
            autoRepayAtCancel=True,
        )

    def execute(self):
        self.case.order(self.maker, "sell", ".04", 2070)
        self.print_trade(2050)

    def row(self, plan):
        return self.f.api("/spot/conditions?id=" + plan, self.user)["items"][0]

    def check_fill(self, plan):
        p = self.row(plan)
        assert (p["winner"], p["state"], p["order"]["filled"]) == (
            "stopLoss",
            "working",
            "0.04",
        )
        rows = self.f.api("/margin/history?plan=" + plan, self.user)["items"]
        assert sum(e["action"] == "borrow" for e in rows) == 1
        paid = next(e for e in rows if e["source"] == "fill")
        stamp = paid["fill"]
        assert (
            paid["asset"],
            paid["principal"],
            stamp["price"],
            stamp["quantity"],
        ) == ("ETH", "0.035", "2070", "0.04")
        execution = self.f.api(
            "/orders/receipt?"
            + urlencode({"order": paid["order"], "fill": stamp["seq"]}),
            self.user,
        )
        fill = execution["items"][0]
        assert (
            execution["detail"]["marginCondition"]["id"] == plan
            and fill["commission"]["paid"] == "0.00004"
        )
        assert {r["id"] for r in fill["marginRepayments"]} == {
            e["id"] for e in rows if e["fill"] and e["fill"]["seq"] == stamp["seq"]
        }
        at = stamp["atMs"] // 60000 * 60000
        filters = dict(
            source="venue-spot", interval="1m", symbol="ETHUSDT", account="margin"
        )
        marks = self.f.api("/klines/mine", self.user, {**filters, "times": [at]})
        assert marks["markers"][0]["buy"]["baseVolume"] == "0.04"
        tape = self.f.api(
            "/klines/mine/trades?"
            + urlencode({**filters, "openTime": at, "side": "buy"}),
            self.user,
        )["rows"]
        assert (
            len(tape) == 1
            and tape[0]["orderId"] == paid["order"]
            and tape[0]["price"] == "2070"
        )
        return p, stamp["seq"]

    def finish(self, plan):
        r = self.row(plan)
        result = self.f.cmd(
            self.user,
            "reduce_spot_condition",
            id=plan,
            expected=r["reductionTerms"],
            remaining=".04",
        )
        paid = Decimal(result["marginReturn"]["repaid"])
        assert (
            paid > 0
            and paid + Decimal(result["marginReturn"]["available"])
            == Decimal(result["released"])
            == 42
        )
        self.f.cmd(self.user, "cancel_spot_condition", id=plan)
        self.case.move(self.user, WALLET, 100)
        self.f.cmd(self.user, "repay", symbol="ETH", asset="USDT", repayAll=True)
        assert self.row(plan)["marginCredit"]["openPrincipal"] == "0"
        assert self.case.wallet(self.user, WALLET, field="held") == 0
        assert self.case.me(self.user)["marginAccount"]["assets"]["ETH"]["owed"] == "0"
        audit = self.f.api("/margin/conditions/audit", self.admin)
        assert audit["mismatches"] == 0
        for check in [
            "audit-wallets",
            "audit-trade-fees",
            "audit-spot-reductions",
            "audit-margin-conditions",
        ]:
            self.f.cli(check)
        self.case.tearDown()
        return audit


def main():
    with ExitStack() as stack:
        flow = MarginFlow(stack)
        plan = flow.place()
        assert plan["marginCredit"]["borrowed"] == "180"
        flow.execute()
        _, fill = flow.check_fill(plan["id"])
        audit = flow.finish(plan["id"])
        print(
            json.dumps(
                {
                    "network": "private EVM",
                    "openedUSDT": "180",
                    "fill": fill,
                    "fillPrice": "2070",
                    "fillSize": "0.04",
                    "repaidEthPrincipal": "0.035",
                    "remainingUSDTPrincipal": "0",
                    **audit,
                }
            )
        )


if __name__ == "__main__":
    main()
