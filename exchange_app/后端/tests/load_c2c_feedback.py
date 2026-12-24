"""Measure verified order feedback and public scores alongside C2C escrow on two Rust services."""

from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
import json
import sqlite3
from threading import Barrier
from time import perf_counter
import uuid

from load_market import stats
from run_c2c_blocks import merchant
from run_insurance_settlements import FundedExchange
from test_c2c_ads import AdHelpers
from test_c2c_experience import settle
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def main():
    writers = readers = 64
    rails = ('alipay', 'wechat', 'bank')
    with ExitStack() as stack:
        exchange = FundedExchange(stack, capacity=12)
        f = exchange.f
        peer = stack.enter_context(second_service(f))
        business = AdHelpers()
        business.f = f
        business.admin = exchange.admin
        shops = [merchant(exchange, business, '评价压测商家' + str(i), '7') for i in range(8)]
        buyers = [business.user('评价压测买家' + str(i)) for i in range(writers//2)]
        gate = Barrier(writers + readers)

        def trade(i):
            buyer, _, _ = buyers[i % len(buyers)]
            seller, subject, ad, _, _ = shops[i % len(shops)]
            primary, other = (f, peer) if i % 2 else (peer, f)
            rows = []
            gate.wait(30)
            for j, rail in enumerate(rails):
                started = perf_counter()
                order = primary.cmd(buyer, 'p2p_order', ad=ad, channel=rail, quantity='1')['id']
                settle(other, buyer, seller, order)
                published = perf_counter()
                nonce = uuid.uuid4().hex
                data = dict(
                    order=order,
                    expected='0',
                    rating='positive',
                    text='已核对到账后放币',
                    anonymous=i % 2 == 0,
                    tags=['smooth'],
                )
                ack = primary.cmd(buyer, 'c2c_feedback_write', nonce=nonce, **data)
                ms = (perf_counter() - published) * 1000
                assert other.cmd(buyer, 'c2c_feedback_write', nonce=nonce, **data) == ack
                reply = other.cmd(
                    seller,
                    'c2c_feedback_reply',
                    feedback=ack['feedback'],
                    expected=ack['revision'],
                    text='感谢核实收款',
                )
                rating = 'positive'
                if (i + j) % 4 == 0:
                    rating = 'negative'
                    primary.cmd(
                        buyer,
                        'c2c_feedback_write',
                        **(
                            data
                            | dict(
                                expected=reply['revision'],
                                rating=rating,
                                text='双方沟通实际到账的时间比较长',
                                tags=['slow_release'],
                            )
                        ),
                    )
                elif (i + j) % 7 == 0:
                    primary.cmd(buyer, 'c2c_feedback_delete', order=order, expected=reply['revision'])
                    rating = None
                rows.append((subject, rating, ms, (perf_counter() - started) * 1000))
            return rows

        def browse(i):
            primary = f if i % 2 else peer
            subject = shops[i % len(shops)][1]
            samples = []
            gate.wait(30)
            for j in range(20):
                start = perf_counter()
                if j % 2:
                    page = primary.api('/c2c/feedback/profiles/' + subject + '?limit=5')
                    assert page['subject'] == subject and all(
                        'order' not in r
                        and 'expected' not in r
                        and (not r['anonymous'] or r['nickname'] is None)
                        for r in page['items']
                    )
                else:
                    page = primary.api('/c2c/market?channel=' + rails[j % 3] + '&minPositive=50&limit=5')
                    assert all(
                        s['positive'] > 0 and s['positive'] >= s['negative']
                        for s in (r['feedbackScore'] for r in page['items'])
                    )
                samples.append((perf_counter() - start) * 1000)
            return samples

        with ThreadPoolExecutor(readers + writers) as pool:
            orders = [pool.submit(trade, i) for i in range(writers)]
            reads = [pool.submit(browse, i) for i in range(readers)]
            rows = [r for task in orders for r in task.result()]
            times = [ms for task in reads for ms in task.result()]
        for seller, subject, _, address, _ in shops:
            expected = Counter(r[1] for r in rows if r[0] == subject)
            assert f.api('/c2c/feedback/profiles/' + subject)['score'] == dict(
                positive=expected['positive'], negative=expected['negative']
            )
            assert business.wallet(seller, 'merchant_bond', field='held') == 100
            assert exchange.node.token_balance(address) == 155 * 10**6
        for i, (buyer, _, _) in enumerate(buyers):
            assert business.wallet(buyer) == len(range(i, writers, len(buyers))) * len(rails)
        report = business.audit()['summary']
        assert report['mismatches'] == report['feedbackDifferences'] == 0 and report['feedbackCount'] == sum(
            r[1] is not None for r in rows
        )
        assert command(f, 'audit-wallets')['mismatches'] == 0
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT count(*) FROM p2p_orders WHERE state='filled'").fetchone() == (
                len(rows),
            )
            assert db.execute('SELECT count(*) FROM c2c_feedback').fetchone() == (len(rows),)
            assert not db.execute('pragma foreign_key_check').fetchall()
        business.tearDown()
        print(
            json.dumps(
                dict(
                    clients=readers + writers,
                    services=2,
                    merchants=len(shops),
                    buyers=len(buyers),
                    rails=3,
                    settled=len(rows),
                    repeatedReceipts=len(rows),
                    publicReads=len(times),
                    positive=sum(r[1] == 'positive' for r in rows),
                    negative=sum(r[1] == 'negative' for r in rows),
                    deleted=sum(r[1] is None for r in rows),
                    feedbackMs=stats([r[2] for r in rows]),
                    marketAndProfileMs=stats(times),
                    orderToReplyAndRevisionMs=stats([r[3] for r in rows]),
                    mismatches=0,
                )
            )
        )


if __name__ == '__main__':
    main()
