"""Measure concurrent refund adjudication, private order reads and perp fills in two Rust processes."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from argparse import ArgumentParser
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


def main(single_overpayment=False):
    shops, rounds, readers, traders = 12, 8, 6, 6
    case = ExpressCase()
    case.setUp()
    try:
        f = case.f

        merchants=[case.merchant("refund-shop-"+str(i))[0] for i in range(shops)]
        per_shop=1 if single_overpayment else rounds//2
        buyers=[t for t,_,_ in enroll(case,shops*per_shop,"refund-buyer")]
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
                if single_overpayment:
                    terms = {"orderFiat":"7", "excess":"0.19"}
                    f.cmd(merchant,"c2c_record_incoming",id=oid,revision=0,channel=rail,
                          reference="P-"+oid,amount="7.19",received=case.read(merchant,oid)["created"],
                          source="manual",checked=True,overpayment=terms)
                    key=uuid.uuid4().hex
                    proof=f.release_proof(merchant,oid,key)
                    f.cmd(merchant,"p2p_step",id=oid,step="release",nonce=key,verification={**proof,"overpayment":terms})
                    seq=case.read(buyer,oid)["incoming"]["active"]["overpayment"]["review"]
                else:
                    seq = f.cmd(
                        buyer, "p2p_step", id=oid, step="dispute", reason="核对本单付款"
                    )["review"]
                sent = ReviewHelpers.upload(case, merchant, seq, receipt_png(60))["id"]
                received = ReviewHelpers.upload(case, buyer, seq, receipt_png(160))[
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
                    oid, seq, rail, stamp, sent, received = orders[j]
                    start = time.perf_counter()
                    if i < shops:
                        body = dict(
                            id=oid,
                            review=seq,
                            expected=dict(revision=0, state="none"),
                            channel=rail,
                            amount="0.19" if single_overpayment else "7",
                            paidAmount="7.19" if single_overpayment else "7",
                            paidReference="P-" + oid,
                            sentReference="O-" + oid,
                            sentAt=stamp,
                            originalRoute=True,
                            evidence=sent,
                        )
                        nonce = uuid.uuid4().hex
                        saved = server.cmd(
                            merchant, "c2c_refund_report", nonce=nonce, **body
                        )
                        if j % 2 == 0:
                            assert (peer if server is f else f).cmd(
                                merchant, "c2c_refund_report", nonce=nonce, **body
                            ) == saved
                        server.cmd(
                            buyer,
                            "c2c_refund_confirm",
                            id=oid,
                            review=seq,
                            expected=dict(revision=1, state="reported"),
                            checked=True,
                            channel=rail,
                            amount=body["amount"],
                            receivedReference="I-" + oid,
                            receivedAt=stamp,
                            evidence=received,
                        )
                        close=dict(review=seq,reason="核对双方回执",refundCheck=dict(revision=1, state="confirmed"))
                        if single_overpayment:
                            server.cmd(case.admin,"c2c_review_close",**close)
                        else:
                            server.cmd(case.admin,"p2p_step",id=oid,step="resolve_refund",**close)
                    elif i < shops + readers:
                        data = server.api("/c2c/orders/" + oid, buyer)
                        assert data["id"] == oid and "O-" + oid.upper() not in str(data)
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
        assert report["fiatRefunds"] == report["confirmedFiatRefunds"] == len(writes)
        assert report["mismatches"] == 0
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*),count(DISTINCT settlement_event) FROM c2c_fiat_refund_events WHERE action='apply'"
            ).fetchone() == (len(writes), 0 if single_overpayment else len(writes))
            assert not db.execute("PRAGMA foreign_key_check").fetchall()
        if single_overpayment:
            assert report["openOverpaymentReviews"]==0 and report["overpayments"]==len(writes)
            assert all(sum(case.wallet(t) for t in group)==rounds for _,group,_ in actors)
        case.f.cli("audit-wallets")
        case.tearDown()
        print(
            json.dumps(
                dict(
                    processes=2,
                    clients=shops + readers + traders,
                    refunds=len(writes),
                    purpose="excess" if single_overpayment else "full",
                    retries=shops * rounds // 2,
                    receiptReads=len(reads),
                    perpFills=len(fills),
                    reportConfirmSettle=stats(writes),
                    read=stats(reads),
                    perp=stats(fills),
                    mismatches=0,
                )
            )
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    options=ArgumentParser()
    options.add_argument("--single-overpayment",action="store_true")
    main(options.parse_args().single_overpayment)
