"""A locally finalized ERC20 funds both sides of an actual spot-indexed SOL close."""

from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
import json
import sqlite3

from run_insurance_settlements import FundedExchange


def main():
    with ExitStack() as stack:
        e = FundedExchange(stack)
        long, _, _ = e.trader("close-owner", 240)
        short, _, _ = e.trader("paired-short", 180)
        book, _, _ = e.trader("close-maker", 200)
        e.order(long, "buy", 2, 100)
        e.order(short, "sell", 2, 100)
        lot = e.f.api("/positions/risk?symbol=SOLUSDT", long)["selected"]["id"]
        e.f.cmd(
            e.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=500,
            takerPpm=1000,
            expected="0",
        )
        e.order(book, "buy", ".4", 102)
        e.order(book, "buy", ".3", 101)

        def balance(t):
            return e.case.wallet(t, "futures")

        before = balance(long)
        preview = e.f.api(
            "/positions/close-quote",
            long,
            dict(contract=lot, quantity="1", price="98", type="market"),
        )["depth"]

        def close(token, side, qty, px, **terms):
            return e.case.order(
                token,
                side,
                qty,
                px,
                sym="SOL",
                venue="perp",
                intent="close",
                contract=lot,
                **terms,
            )

        close_id = close(long, "sell", "1", "98", kind="market")["id"]

        def receipt(token, oid):
            return e.f.api("/orders/receipt?order=" + oid, token)

        result = receipt(long, close_id)["detail"]["closeSettlement"]
        assert result["quantity"] == preview["quantity"] == "0.7"
        assert result["walletChange"] == preview["netAtQuotedFee"] == "8.0289"
        assert balance(long) - before == Decimal("8.0289")
        short_close = close(short, "buy", ".5", 100)["id"]
        long_close = close(long, "sell", ".5", 100)["id"]
        a = receipt(short, short_close)["items"][0]["settlement"]
        b = receipt(long, long_close)["items"][0]["settlement"]
        assert a["fill"] == b["fill"] and a["returnMovement"] != b["returnMovement"]
        assert a["pnlMovement"] is None and b["pnlMovement"] is None
        assert a["fee"] == "0.025" and b["fee"] == "0.05"
        e.f.stop()
        e.f.start()
        assert receipt(long, close_id)["detail"]["closeSettlement"] == result
        report = e.f.api("/positions/settlements/audit", e.admin)
        assert report["mismatches"] == 0 and report["receipts"] == 4
        with closing(sqlite3.connect(e.f.db)) as db:
            assert db.execute("SELECT sum(amount) FROM deposits").fetchone() == (
                620 * 10**8,
            )
        for check in (
            "audit-perp-closes",
            "audit-wallets",
            "audit-trade-fees",
            "audit-support",
        ):
            e.f.cli(check)
        e.case.tearDown()
        print(
            json.dumps(
                dict(
                    verifiedERC20="620",
                    closePrints=3,
                    closingSides=4,
                    partialSize="0.7",
                    average=result["averagePrice"],
                    released=result["margin"],
                    realized=result["realizedPnl"],
                    fee=result["fee"],
                    walletChange=result["walletChange"],
                    differences=0,
                )
            )
        )


def deep_book():
    with ExitStack() as stack:
        e = FundedExchange(stack)
        long, _, _ = e.trader("deep-close-long", 120)
        short, _, _ = e.trader("deep-close-short", 120)
        e.order(long, "buy", 1, 100)
        e.order(short, "sell", 1, 100)
        lot = e.f.api("/positions/risk?symbol=SOLUSDT", long)["selected"]["id"]

        def reduce(token, side, quantity, price):
            return e.case.order(
                token,
                side,
                quantity,
                price,
                sym="SOL",
                venue="perp",
                intent="close",
                contract=lot,
            )

        def offer(_):
            return reduce(short, "buy", "0.0001", 101)["id"]

        with ThreadPoolExecutor(16) as pool:
            ids = list(pool.map(offer, range(4097)))
        assert len(set(ids)) == 4097

        def preview():
            return e.f.api(
                "/positions/close-quote",
                long,
                dict(contract=lot, quantity="0.0002", price="100", type="market"),
            )["depth"]

        capped = preview()
        assert capped["outcome"] == "scan_limit" and capped["scanLimit"] == 4096
        out = reduce(long, "sell", "0.0001", 100)
        assert out["filled"] == "0.0001"
        available = preview()
        assert (
            available["outcome"] == "filled"
            and available["quantity"] == "0.0002"
            and available["averagePrice"] == "101"
        )
        e.f.cli("audit-perp-closes")
        e.f.cli("audit-wallets")
        e.case.tearDown()
        print(
            json.dumps(
                dict(
                    realReduceOrders=len(ids),
                    quoteLimit=capped["scanLimit"],
                    remainingOrders=4096,
                    subsequentExecutable=available["quantity"],
                    differences=0,
                )
            )
        )


if __name__ == "__main__":
    parser = ArgumentParser()
    parser.add_argument(
        "--deep-book",
        action="store_true",
        help="Place 4,097 real resting reduce orders on one funded contract",
    )
    if parser.parse_args().deep_book:
        deep_book()
    else:
        main()
