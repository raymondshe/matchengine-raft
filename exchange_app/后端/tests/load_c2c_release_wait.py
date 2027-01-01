"""Exercise concurrent paid queues, replay of buyer reminders and seller finality on a private EVM ledger."""

import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from threading import Barrier

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_c2c_release_wait import mature_payment


def main():
    shops, rounds, readers, traders = 8, 12, 12, 4
    rails = ("alipay", "wechat", "bank")
    with ExitStack() as stack:
        e = FundedExchange(stack)
        f = e.f
        case = AdHelpers()
        case.f, case.admin = f, e.admin
        actors = []
        for i in range(shops):
            sell, mid, _ = case.user("followup-shop-" + str(i))
            buy, _, _ = case.user("followup-buyer-" + str(i))
            e.deposit(sell, 500)
            f.cmd(sell, "merchant_apply")
            f.cmd(
                case.admin,
                "merchant_review",
                target=mid,
                decision="approved",
                required="100",
                reason="链上入金已确认",
            )
            f.cmd(sell, "merchant_pledge", quantity="100")
            ad = case.ad(sell, "7", stock="25", rails=rails)
            actors.append((sell, mid, buy, ad))
        peer = stack.enter_context(second_service(f))

        def reserve(i,j):
            _,_,buyer,ad=actors[i]
            api=(f,peer)[(i+j)%2]
            oid=api.cmd(buyer,"p2p_order",ad=ad,quantity="1",channel=rails[j%3])["id"]
            api.cmd(buyer,"p2p_step",id=oid,step="paid")
            mature_payment(f,oid)
            return oid,case.read(buyer,oid)["releaseWait"]["period"]
        pending=[[reserve(i,j) for j in range(2)] for i in range(shops)]
        market = actors[-1][0]
        case.move(market, "futures", 100)
        case.order(
            market,
            "sell",
            str(traders * rounds / 10),
            "100",
            sym="SOL",
            venue="perp",
            leverage=5,
        )
        for merchant, _, _, _ in actors[:traders]:
            case.move(merchant, "futures", 50)
        gate = Barrier(shops + readers + traders)

        def client(i):
            durations = []
            gate.wait(20)
            for j in range(rounds):
                api, other = (f, peer) if (i + j) % 2 else (peer, f)
                actor = i - shops - readers if i >= shops + readers else i % shops
                merchant, mid, buyer, _ = actors[actor]
                start = time.perf_counter()
                if i < shops:
                    oid,period=pending[i][j] if j<2 else reserve(i,j)
                    key = uuid.uuid4().hex
                    args = dict(id=oid, period=period, previousReminder="0")
                    ack = api.cmd(buyer, "c2c_release_remind", nonce=key, **args)
                    assert (
                        other.cmd(buyer, "c2c_release_remind", nonce=key, **args) == ack
                    )
                    other.release(merchant, oid)
                elif i < shops + readers:
                    items = api.api("/c2c/orders?state=release_inbox", merchant)[
                        "items"
                    ]
                    assert all(
                        x["state"] == "paid" and x["seller"] == mid for x in items
                    )
                    assert other.api("/c2c/market?owner=" + mid)["shop"]["id"] == mid
                    if j % 3 == 0:
                        assert all(
                            int(r["period"]) > 0
                            for r in api.api("/c2c/release-queue?limit=10", case.admin)[
                                "items"
                            ]
                        )
                else:
                    case.order(
                        merchant,
                        "buy",
                        "0.1",
                        "100",
                        sym="SOL",
                        venue="perp",
                        leverage=5,
                    )
                durations.append((time.perf_counter() - start) * 1000)
            return durations

        count = shops + readers + traders
        with ThreadPoolExecutor(count) as pool:
            measurements = list(pool.map(client, range(count)))
        for sell, mid, buy, _ in actors:
            assert (
                case.wallet(sell, "merchant_bond", field="held") == 100
                and case.wallet(buy) == rounds
            )
            assert (
                f.api("/c2c/market?owner=" + mid)["shop"]["timings30d"]["release"][
                    "samples"
                ]
                == rounds
            )
        report = case.audit()["summary"]
        assert (
            report["mismatches"] == report["waitingForRelease"] == 0
            and report["releaseReminders"] == shops * rounds
        ), report
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT count(*) FROM fills").fetchone() == (
                traders * rounds,
            )
            assert db.execute(
                "SELECT count(*) FROM c2c_release_notices"
            ).fetchone() == (2 * shops * rounds,)
        f.cli("audit-wallets")
        case.tearDown()
        print(
            json.dumps(
                dict(
                    rustProcesses=2,
                    concurrentClients=count,
                    privateChainUSDT=500 * shops,
                    merchantBondUSDT=100 * shops,
                    releaseOrders=shops * rounds,
                    reminders=shops * rounds,
                    idempotentReplays=shops * rounds,
                    sellerQueueReads=readers * rounds,
                    publicProfileReads=readers * rounds,
                    platformQueueReads=readers * (rounds // 3),
                    perpFills=traders * rounds,
                    remindReplayAndRelease=stats(sum(measurements[:shops], [])),
                    readGroup=stats(sum(measurements[shops : shops + readers], [])),
                    mismatches=0,
                )
            )
        )


if __name__ == "__main__":
    main()
