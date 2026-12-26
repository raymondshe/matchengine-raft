"""Measure concurrent short-payment adjudication, private order reads and perp fills in two Rust processes."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
import json
import sqlite3
import time
import uuid

from c2c_load_users import enroll
from load_market import stats
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_c2c_reviews import ReviewHelpers, receipt_png


def main():
    shops, rounds, readers, traders = 12, 8, 6, 6
    case = ExpressCase()
    case.setUp()
    try:
        f = case.f

        merchants=[case.merchant("short-shop-"+str(i))[0] for i in range(shops)]
        per_shop=rounds//2
        buyers=[t for t,_,_ in enroll(case,shops*per_shop,"short-buyer")]
        def prepare(i):
            merchant=merchants[i]
            group=buyers[i*per_shop:(i+1)*per_shop]
            ad = case.ad(merchant, "7", rails=("alipay", "wechat", "bank"))
            orders = []
            for j in range(rounds):
                buyer=group[j%per_shop]
                rail = ("bank", "alipay", "wechat")[(i + j) % 3]
                oid = f.cmd(buyer, "p2p_order", ad=ad, channel=rail, quantity="1")["id"]
                f.cmd(buyer, "p2p_step", id=oid, step="paid")
                seq = f.cmd(
                    buyer, "p2p_step", id=oid, step="dispute", reason="核对本单付款"
                )["review"]
                sent = ReviewHelpers.upload(case, merchant, seq, receipt_png(60))["id"]
                received = ReviewHelpers.upload(case, buyer, seq, receipt_png(160))[
                    "id"
                ]
                final = ReviewHelpers.upload(case, merchant, seq, receipt_png(209))[
                    "id"
                ]
                orders.append(
                    (
                        oid,
                        seq,
                        rail,
                        case.read(merchant, oid)["created"],
                        sent,
                        received,
                        final,
                    )
                )
            return merchant, group, orders

        # Image normalization has a separate bounded worker pool.
        with ThreadPoolExecutor(2) as pool:
            actors = list(pool.map(prepare, range(shops)))
        maker = actors[-1][0]
        case.move(maker, "futures", 200)
        case.order(
            maker,
            "sell",
            str(traders * rounds / 10),
            "100",
            sym="SOL",
            venue="perp",
            leverage=5,
        )
        for merchant, _, _ in actors[:traders]:
            case.move(merchant, "futures", 100)
        gate = Barrier(shops + readers + traders)
        writes, reads, fills = [], [], []
        with second_service(f) as peer:

            def exercise(i):
                latencies = []
                gate.wait(20)
                for j in range(rounds):
                    server = (peer, f)[(i + j) % 2]
                    merchant, group, orders = actors[i % shops]
                    buyer=group[j%per_shop]
                    oid, seq, rail, stamp, sent, received, final = orders[j]
                    start = time.perf_counter()
                    if i < shops:
                        body = dict(
                            id=oid,
                            review=seq,
                            revision=0,
                            channel=rail,
                            amount="5.01",
                            reference="FIRST-" + oid,
                            happened=stamp,
                            checked=True,
                            evidence=sent,
                        )
                        nonce = uuid.uuid4().hex
                        saved = server.cmd(
                            merchant, "c2c_short_report", nonce=nonce, **body
                        )
                        if j % 2 == 0:
                            assert (peer if server is f else f).cmd(
                                merchant, "c2c_short_report", nonce=nonce, **body
                            ) == saved
                        server.cmd(
                            buyer,
                            "c2c_short_accept",
                            id=oid,
                            review=seq,
                            revision=1,
                            amount="1.99",
                            original="5.01",
                            checked=True,
                        )
                        topup = dict(
                            id=oid,
                            review=seq,
                            revision=2,
                            channel=rail,
                            amount="1.99",
                            reference="WIRE-" + oid,
                            happened=stamp,
                            checked=True,
                            evidence=received,
                        )
                        server.cmd(buyer, "c2c_short_sent", **topup)
                        server.cmd(
                            merchant,
                            "c2c_short_confirm",
                            **{**topup, "revision": 3, "evidence": final},
                        )
                        server.cmd(
                            case.admin,
                            "p2p_step",
                            id=oid,
                            review=seq,
                            step="resolve_release",
                            shortfallCheck=dict(revision=4, state="confirmed"),
                            reason="独立核实两笔到账",
                        )
                    elif i < shops + readers:
                        data = server.api("/c2c/orders/" + oid, buyer)
                        assert data["id"] == oid and "FIRST-" + oid.upper() not in str(
                            data
                        )
                    else:
                        ack = server.cmd(
                            actors[i - shops - readers][0],
                            "order",
                            symbol="SOL",
                            venue="perp",
                            type="limit",
                            side="buy",
                            price="100",
                            quantity=".1",
                            leverage=5,
                        )
                        assert ack["filled"] == "0.1"
                    latencies.append(1000 * (time.perf_counter() - start))
                return latencies

            with ThreadPoolExecutor(shops + readers + traders) as pool:
                for i, samples in enumerate(
                    pool.map(exercise, range(shops + readers + traders))
                ):
                    (
                        writes if i < shops else reads if i < shops + readers else fills
                    ).extend(samples)
        report = case.audit()["summary"]
        assert report["shortfallEvents"] == 4 * len(writes) and report[
            "shortfallsConfirmed"
        ] == len(writes)
        assert report["mismatches"] == 0
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*),count(DISTINCT review) FROM c2c_shortfall_closures WHERE result='resolve_release'"
            ).fetchone() == (len(writes), len(writes))
            assert not db.execute("PRAGMA foreign_key_check").fetchall()
        case.f.cli("audit-wallets")
        case.tearDown()
        print(
            json.dumps(
                dict(
                    processes=2,
                    clients=shops + readers + traders,
                    shortfalls=len(writes),
                    verifiedCommands=5 * len(writes),
                    retries=shops * rounds // 2,
                    receiptReads=len(reads),
                    perpFills=len(fills),
                    wholeReviewMs=stats(writes),
                    read=stats(reads),
                    perp=stats(fills),
                    mismatches=0,
                )
            )
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    main()
