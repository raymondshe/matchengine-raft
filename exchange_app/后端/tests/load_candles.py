"""Measure dense trade history through the HTTP API on a disposable loopback ledger."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from itertools import islice
from threading import Barrier
from urllib.request import Request, urlopen

from load_market import stats
from test_platform import PlatformCase


START = 1709164800  # 2024-02-29 00:00:00 UTC
COUNT, PER_SECOND, READERS, ROUNDS = 120_000, 1000, 8, 3
INTERVALS = {'1s': 1, '1m': 60, '1h': 3600, '1d': 86400}


def decimal_atoms(n):
    return f'{n // 10**8}.{n % 10**8:08d}'.rstrip('0').rstrip('.')


def subsecond(i):
    # Preserve mixed legacy timestamps and include ties in each high-volume second.
    return None if i % 17 == 0 else (i % PER_SECOND) // 2

def fixture_rows(buy, sell, expected, activity):
    for i in range(COUNT):
        ts, price, quantity = START + i // PER_SECOND, 200_000_000_000 + (i * 37) % 251, 1 + i % 17
        for frame, seconds in INTERVALS.items():
            opened = ts - ts % seconds
            bar = expected[frame].setdefault(opened, [price, price, price, price, 0])
            bar[1], bar[2], bar[3], bar[4] = max(bar[1], price), min(bar[2], price), price, bar[4] + quantity
            totals = activity[frame].setdefault(str(opened*1000), [0,0,0,0])
            amount = price*quantity//10**8
            totals[0] += 1
            totals[1] += amount
            if i%2==0:
                totals[2] += quantity
                totals[3] += amount
        yield buy, sell, price, quantity, ts, 'buy' if i%2==0 else 'sell', subsecond(i)

def verify_tape(f, first_seq, owner=None):
    count = min(60 * PER_SECOND, COUNT)
    path = 'mine/trades' if owner else 'trades'
    base = (f'/klines/{path}?source=venue-spot&symbol=ETHUSDT'
            f'&interval=1m&openTime={START*1000}&limit=100')
    if owner:
        token, order_id = owner
        base += '&account=spot&side=buy'
    timings = []
    remaining = count
    cursor = None
    while remaining:
        started = time.perf_counter()
        path=base + ('&cursor='+cursor if cursor else '')
        headers=f.request_headers(path,'GET',token=token if owner else '')
        with urlopen(Request(f.base+'/api'+path, headers=headers), timeout=15) as response:
            page = json.load(response)
        timings.append((time.perf_counter()-started)*1000)
        assert len(page['rows']) == min(remaining,100)
        for row in page['rows']:
            remaining -= 1
            price, qty = 200_000_000_000+(remaining*37)%251, 1+remaining%17
            ms=subsecond(remaining)
            expected=dict(seq=str(first_seq+remaining), time=(START+remaining//PER_SECOND)*1000+(ms or 0),
                               price=decimal_atoms(price),quantity=decimal_atoms(qty),
                               quoteVolume=decimal_atoms(price*qty//10**8),takerSide='buy' if remaining%2==0 else 'sell')
            if ms is not None: expected['timePrecision']='ms'
            if owner: expected.update(side='buy', orderId=order_id, intent='open', liquidity='taker' if remaining%2==0 else 'maker')
            assert row==expected
        cursor=page['nextCursor']
        assert bool(cursor)==bool(remaining)
    return {'rows_verified':count,'pages':len(timings),**stats(timings)}


def main():
    case = PlatformCase()
    case.setUpClass()
    try:
        seller, _, _ = case.user('chartmaker')
        buyer, _, _ = case.user('chartbuyer')
        case.credit(seller, 1, native=True)
        case.credit(buyer, 1000)
        case.move(seller, 'spot', 1, 'ETH')
        case.move(buyer, 'spot', 1000)
        case.order(seller, 'sell', '.02', 2000)
        case.order(buyer, 'buy', '.02', 2000)
        expected = {key: {} for key in INTERVALS}
        activity = {key: {} for key in INTERVALS}
        with closing(sqlite3.connect(case.f.db, timeout=30)) as db:
            buy, sell = db.execute('SELECT buy,sell FROM fills LIMIT 1').fetchone()
            first_seq = db.execute('SELECT MAX(seq)+1 FROM fills').fetchone()[0]
            history = fixture_rows(buy, sell, expected, activity)
            # Prepare the archive in short transactions so the live funding sampler can also write.
            while batch := list(islice(history, 1000)):
                with db:
                    db.executemany("INSERT INTO fills(buy,sell,venue,symbol,price,quantity,created,taker_side,subsecond_ms) "
                                   "VALUES(?,?,'spot','ETH',?,?,?,?,?)", batch)
        rows = {key: [[ts * 1000, *map(decimal_atoms, bar)] for ts, bar in bars.items()]
                for key, bars in expected.items()}
        end = (START + (COUNT - 1) // PER_SECOND) * 1000
        details = {key: {ts:dict(trades=str(n),quoteVolume=decimal_atoms(q),takerBuyVolume=decimal_atoms(b),
                                 takerBuyQuoteVolume=decimal_atoms(bq)) for ts,(n,q,b,bq) in group.items()}
                   for key,group in activity.items()}
        ready = Barrier(READERS)

        def read(i):
            ready.wait()
            samples = []
            for j in range(ROUNDS):
                interval = list(INTERVALS)[(i + j) % len(INTERVALS)]
                url = (f'{case.f.base}/api/klines?source=venue-spot&symbol=ETHUSDT&interval={interval}'
                       f'&limit=320&startTime={START * 1000}&endTime={end}&details=true&activity=true')
                started = time.perf_counter()
                with urlopen(url, timeout=90) as response:
                    page = json.load(response)
                samples.append((time.perf_counter() - started) * 1000)
                assert page['rows'] == rows[interval] and page['asOf'] == end+(subsecond(COUNT-1) or 0), interval
                assert page['asOfPrecision'] == ('s' if subsecond(COUNT-1) is None else 'ms')
                assert page['activity'] == details[interval], interval
            return samples

        with ThreadPoolExecutor(max_workers=READERS) as pool:
            timings = [ms for client in pool.map(read, range(READERS)) for ms in client]
        def private_read(i):
            token, side = (seller,'sell') if i%2 else (buyer,'buy')
            ready.wait()
            samples = []
            for j in range(ROUNDS):
                frame = list(INTERVALS)[(i+j)%len(INTERVALS)]
                bucket_rows = rows[frame]
                args = dict(source='venue-spot',symbol='ETHUSDT',interval=frame,account='spot',times=[bar[0] for bar in bucket_rows])
                started = time.perf_counter()
                result = case.f.api('/klines/mine', token, args)
                samples.append((time.perf_counter()-started)*1000)
                assert result['markers'] == [
                    {'time':bar[0],side:dict(trades=details[frame][str(bar[0])]['trades'],baseVolume=bar[5],
                                            quoteVolume=details[frame][str(bar[0])]['quoteVolume'])} for bar in bucket_rows]
                assert case.f.api('/klines/mine',token,dict(**args,known=result['tag'])).get('unchanged')
            return samples
        with ThreadPoolExecutor(max_workers=READERS) as pool:
            private_timings = [ms for client in pool.map(private_read, range(READERS)) for ms in client]
        print(json.dumps({'archived_fills': COUNT, 'fills_per_historical_second': PER_SECOND,
                          'readers': READERS, 'queries': len(timings), **stats(timings),
                          'tape':verify_tape(case.f, first_seq), 'account_markers':stats(private_timings),
                          'account_tape':verify_tape(case.f, first_seq, (buyer,buy))}), flush=True)
        case.tearDown()
    finally:
        case.doClassCleanups()


if __name__ == '__main__':
    main()
