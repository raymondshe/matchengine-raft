"""Measure self-trade prevention, independent executions and book reads on an isolated ledger."""

import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier

from load_market import stats
from test_platform import PlatformCase


def main():
    case = PlatformCase()
    case.setUpClass()
    service = case.f
    makers, buyers, rounds, readers = 2048, 24, 16, 8
    try:
        owner, _, _ = case.user('stp-maker')
        peer, _, _ = case.user('stp-liquidity')
        case.credit(owner, 8, native=True)
        case.move(owner, 'spot', 8, 'ETH')
        case.credit(owner, 100)
        case.move(owner, 'spot', 100)
        case.credit(peer, '.01', native=True)
        case.move(peer, 'spot', '.01', 'ETH')
        case.credit(peer, 500)
        case.move(peer, 'futures', 500)

        accounts = []
        for i in range(buyers):
            account, _, _ = case.user('stp-buyer-' + str(i))
            case.credit(account, 100)
            case.move(account, 'futures', 100)
            accounts.append(account)

        def make_order(_):
            return case.order(owner, 'sell', '.003', 1950)['id']

        with ThreadPoolExecutor(16) as pool:
            original_orders = set(pool.map(make_order, range(makers)))
        assert len(original_orders) == makers
        external = case.order(peer, 'sell', '.006', 1950)['id']
        size = Decimal('.05') * buyers * rounds
        case.order(peer, 'sell', size, 100, sym='SOL', venue='perp', leverage=5)
        body = dict(venue='spot', symbol='ETH', side='buy', type='limit', price='1950', quantity='.01')
        key = uuid.uuid4().hex
        clients = 1 + buyers + readers
        barrier = Barrier(clients + 1)

        def worker(client):
            barrier.wait(timeout=15)
            timings = []
            if client == 0:
                start = time.perf_counter()
                ack = service.cmd(owner, 'order', nonce=key, **body)
                assert (ack['state'], ack['filled'], ack['remaining'], ack['preventedMatchCount']) == (
                    'open',
                    '0.006',
                    '0.004',
                    makers,
                )
                return 'protection', [(time.perf_counter() - start) * 1000], ack
            for _ in range(rounds):
                start = time.perf_counter()
                if client <= buyers:
                    ack = case.order(
                        accounts[client - 1], 'buy', '.05', 100, sym='SOL', venue='perp', leverage=5
                    )
                    assert ack['state'] == 'filled' and ack['filled'] == '0.05'
                else:
                    depth = service.api('/depth?source=venue-spot&symbol=ETHUSDT')
                    assert depth['source'] == 'venue-spot'
                timings.append((time.perf_counter() - start) * 1000)
            return ('fills' if client <= buyers else 'depth'), timings, None

        with ThreadPoolExecutor(clients) as pool:
            jobs = [pool.submit(worker, i) for i in range(clients)]
            start = time.perf_counter()
            barrier.wait(timeout=15)
            results = [job.result() for job in jobs]
        elapsed = time.perf_counter() - start
        ack = results[0][2]
        assert service.cmd(owner, 'order', nonce=key, **body) == ack
        seen, pages = set(), []
        path = '/orders/prevented-matches?order=' + ack['id'] + '&limit=100'
        cursor = ''
        while True:
            start = time.perf_counter()
            page = service.api(path + ('&before=' + cursor if cursor else ''), owner)
            pages.append((time.perf_counter() - start) * 1000)
            for record in page['items']:
                maker = record['maker']
                assert record['taker']['id'] == ack['id'] and record['taker']['released'] == '0'
                assert maker['released'] == '0.003' and maker['asset'] == 'ETH' and maker['after'] == '0'
                assert maker['id'] not in seen
                seen.add(maker['id'])
            cursor = page['next']
            if not cursor:
                break
        assert seen == original_orders
        with closing(sqlite3.connect(service.db)) as db:
            assert db.execute("SELECT sell,quantity FROM fills WHERE venue='spot'").fetchall() == [
                (external, 600000)
            ]
            assert db.execute(
                "SELECT COUNT(*), SUM(quantity) FROM fills WHERE venue='perp'"
            ).fetchone() == (buyers * rounds, int(size * 10**8))
            assert db.execute('SELECT count(*) FROM prevented_matches').fetchone() == (makers,)
            assert db.execute(
                "SELECT SUM(held) FROM wallets WHERE wallet='spot' AND asset='USDT'"
            ).fetchone() == (780000000,)
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
            for field, index in [
                ('taker', 'prevented_taker'),
                ('maker', 'prevented_maker'),
                ('uid', 'prevented_owner'),
            ]:
                plan = db.execute(
                    'EXPLAIN QUERY PLAN SELECT * FROM prevented_matches WHERE '
                    + field
                    + '=? AND seq<? ORDER BY seq DESC LIMIT 100',
                    ('owner', 1000),
                ).fetchall()
                assert index in str(plan) and 'TEMP B-TREE' not in str(plan)

        tape = service.api(
            '/klines?source=venue-spot&symbol=ETHUSDT&interval=1d&details=true&activity=true'
        )
        assert sum(Decimal(str(row[5])) for row in tape['rows']) == Decimal('.006')
        service.cli('audit-self-trades')
        case.tearDown()
        latency = {
            name: stats([t for kind, times, _ in results if kind == name for t in times])
            for name in ('fills', 'depth')
        }
        print(
            json.dumps(
                dict(
                    clients=clients,
                    accounts=buyers + 2,
                    protected=makers,
                    large_ack_ms=round(results[0][1][0], 2),
                    actual_spot_fills=1,
                    perp_fills=buyers * rounds,
                    depth_reads=readers * rounds,
                    elapsed_s=round(elapsed, 3),
                    receipt_pages=len(pages),
                    receipt_latency=stats(pages),
                    latency=latency,
                    mismatches=0,
                )
            )
        )
    finally:
        case.doClassCleanups()


if __name__ == '__main__':
    main()
