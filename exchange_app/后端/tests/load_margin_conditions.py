"""Two serving processes compete for finite ETH and USDT pools and reconcile retries, fills and cancellations."""

import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier

from load_market import stats
from test_c2c_incoming import second_service
from test_platform import PlatformCase
from test_spot_conditions import leg

WALLET = "margin:ETH"


def main():
    case = PlatformCase()
    case.setUpClass()
    f = case.f
    clients, rounds = 32, 8
    try:
        for coin, amount in (("USDT", 672), ("ETH", ".32")):
            case.credit(case.admin, amount, native=coin == "ETH")
            f.cmd(case.admin, "fund_pool", asset=coin, quantity=str(amount))
        maker, _, _ = case.user("condition-liquidity")
        tape, _, _ = case.user("condition-print")
        for token in [maker, tape]:
            case.credit(token, 1000)
            case.credit(token, 1, native=True)
            case.move(token, "spot", 1000)
            case.move(token, "spot", 1, "ETH")
        case.order(maker, "sell", ".01", 2000)
        case.order(tape, "buy", ".01", 2000)
        users = []
        for n in range(clients):
            token, uid, _ = case.user("condition-load-" + str(n))
            buy = n % 2 == 0
            case.credit(token, 200 if buy else 500)
            case.credit(token, ".25" if buy else ".15", native=True)
            case.move(token, WALLET, ".25" if buy else 500, "ETH" if buy else "USDT")
            users.append((token, buy))
        with second_service(f) as peer, ThreadPoolExecutor(clients) as executor:
            start = Barrier(clients)

            def place(pair):
                i, (token, buy) = pair
                body = dict(
                    kind="spot_condition",
                    symbol="ETH",
                    wallet="margin",
                    side="buy" if buy else "sell",
                    quantity=".01",
                    takeProfit=leg("maker", 1950 if buy else 2050),
                    stopLoss=leg("limit", 2100, 2060)
                    if buy
                    else leg("limit", 1870, 1900),
                    sideEffectType="AUTO_BORROW_REPAY",
                    maxBorrow="21" if buy else ".01",
                    autoRepayAtCancel=True,
                )
                accepted = []
                times = []
                start.wait()
                for j in range(rounds):
                    target, other = (f, peer) if (i + j) % 2 else (peer, f)
                    key = uuid.uuid4().hex
                    at = time.perf_counter()
                    res = target.api("/command", token, body, key, want=(200, 422))
                    times.append((time.perf_counter() - at) * 1000)
                    if "id" in res:
                        assert other.api("/command", token, body, key) == res
                        accepted.append(res["id"])
                    else:
                        assert "不足" in res["error"]
                    other.api("/spot/conditions?state=active&limit=1", token)
                return accepted, times

            results = list(executor.map(place, enumerate(users)))
            total = sum(len(ids) for ids, _ in results)
            assert total == 64, total
            balances = case.me(maker)["marginAccount"]["assets"]
            assert balances["ETH"]["pool"] == balances["USDT"]["pool"] == "0"
            for side, price in [("sell", 1950), ("buy", 2050)]:
                assert case.order(maker, side, ".16", price)["filled"] == "0.16"

            def settle(pair):
                n, (token, buy) = pair
                target = peer if n % 2 else f
                q = target.api(
                    "/orders/cancel-all/quote",
                    token,
                    dict(
                        wallet=WALLET, symbol="ETH", side="all", category="conditions"
                    ),
                )
                if q["count"]:
                    target.cmd(
                        token,
                        "cancel_all_orders",
                        authorization=q["authorization"],
                        nonce=q["id"],
                    )
                coin = "USDT" if buy else "ETH"
                if Decimal(case.me(token)["marginAccount"]["assets"][coin]["owed"]) > 0:
                    case.move(token, WALLET, 200 if buy else ".15", coin)
                    target.cmd(token, "repay", asset=coin, symbol="ETH", repayAll=True)
                assert case.me(token)["marginAccount"]["assets"][coin]["owed"] == "0"

            list(executor.map(settle, enumerate(users)))
        audit = f.api("/margin/conditions/audit", case.admin)
        assert audit["plans"] == 64 and audit["mismatches"] == 0
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*) FROM margin_loan_events WHERE source='condition'"
            ).fetchone() == (64,)
            assert db.execute("SELECT count(*) FROM fills").fetchone() == (33,)
            assert db.execute(
                "SELECT count(*) FROM loans WHERE principal<>0 OR interest<>0"
            ).fetchone() == (0,)
            assert db.execute(
                "SELECT count(*) FROM wallets WHERE wallet='margin:ETH' AND held<>0"
            ).fetchone() == (0,)
            assert not db.execute("PRAGMA foreign_key_check").fetchall()
        f.cli("audit-cancel-orders")
        case.tearDown()
        print(
            json.dumps(
                {
                    "processes": 2,
                    "clients": clients,
                    "submissions": clients * rounds,
                    "accepted": total,
                    "confirmedReplays": total,
                    "insufficientPool": clients * rounds - total,
                    "matchedConditions": 32,
                    "submissionLatency": stats(
                        [t for _, samples in results for t in samples]
                    ),
                    **audit,
                },
                ensure_ascii=False,
            )
        )
    finally:
        case.doClassCleanups()


if __name__ == "__main__":
    main()
