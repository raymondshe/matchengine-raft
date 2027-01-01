"""Bounded mixed-load test against a fresh local exchange process and disposable ledger."""
import json
import argparse
import math
import sqlite3
import statistics
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier, Event

from test_platform import PlatformCase


def stats(samples):
    ordered=sorted(samples)
    return {'p50_ms':round(statistics.median(ordered),2),'p95_ms':round(ordered[math.ceil(len(ordered)*.95)-1],2),
            'p99_ms':round(ordered[math.ceil(len(ordered)*.99)-1],2)}


def main(candles=False, account_charts=False, rounds=20, buyer_count=6, read_through=False):
    writers, readers = 24, 8
    # One extra sell lot keeps the book readable after every buyer has finished.
    supply = max(Decimal(6), Decimal(writers * rounds + buyer_count + 1) / 100)
    spends = [20 * (1 + rounds * len(range(i, writers, buyer_count))) for i in range(buyer_count)]
    capital = max(2000, max(spends))
    case=PlatformCase()
    case.setUpClass()
    try:
        maker,_,_=case.user('loadmaker')
        case.credit(maker,supply,native=True)
        case.move(maker,'spot',supply,'ETH')
        buyers=[]
        for _ in range(buyer_count):
            uid,_,_=case.user('loadbuyer')
            case.credit(uid,capital)
            case.move(uid,'spot',capital)
            buyers.append(uid)
        case.order(maker,'sell',supply,2000)
        # Prewarm the actual quote and order paths before measuring contention.
        for buyer in buyers:
            case.order(buyer,'buy','.01',2000)
        case.f.api('/market?venue=spot&symbol=ETH')

        ready=Barrier(writers+readers+1)
        writers_done=Event()
        def owner_count(token, side, times):
            page = case.f.api('/klines/mine', token, dict(source='venue-spot',account='spot',symbol='ETHUSDT',interval='1d',times=times))
            count = 0
            for mark in page['markers']:
                assert set(mark)=={'time',side} and mark['time'] in times
                flow=mark[side]
                n=int(flow['trades'])
                assert Decimal(flow['baseVolume'])==Decimal(n)/100 and Decimal(flow['quoteVolume'])==20*n
                count+=n
            return count
        def client(i):
            ready.wait()
            latencies=[]
            chart_reads=[]
            private_reads=[]
            cycles=0
            while cycles < rounds or (read_through and i >= writers and not writers_done.is_set()):
                start=time.perf_counter()
                if i<writers:
                    result=case.order(buyers[i%len(buyers)],'buy','.01',2000)
                    assert result['filled']=='0.01' and result['state']=='filled'
                else:
                    result=case.f.api('/market?venue=spot&symbol=ETH')
                    assert result['book']['sell'] and result['fills']
                    last=result['fills'][0]['seq']
                    assert Decimal(result['book']['sell'][0]['quantity'])==supply-Decimal(last)/100, 'book and fills must describe the same committed snapshot'
                latencies.append((time.perf_counter()-start)*1000)
                if candles and i>=writers:
                    start=time.perf_counter()
                    page=case.f.api('/klines?source=venue-spot&symbol=ETHUSDT&interval=1d&limit=2&details=true&activity=true')
                    chart_reads.append((time.perf_counter()-start)*1000)
                    seen=0
                    for row in page['rows']:
                        flow=page['activity'][str(row[0])]
                        count=int(flow['trades'])
                        assert Decimal(row[5])==Decimal(flow['takerBuyVolume'])==Decimal(count)/100
                        assert Decimal(flow['takerBuyQuoteVolume'])==Decimal(flow['quoteVolume'])==20*count
                        seen+=count
                    assert seen>=last, 'chart must include all fills visible to the preceding order book read'
                    if account_charts:
                        start=time.perf_counter()
                        times=[r[0] for r in page['rows']]
                        if i%2:
                            assert owner_count(maker,'sell',times)>=seen
                        else:
                            assert owner_count(buyers[(i-writers)%len(buyers)],'buy',times)>=1
                        private_reads.append((time.perf_counter()-start)*1000)
                cycles+=1
            return latencies,chart_reads,private_reads,time.perf_counter()

        with ThreadPoolExecutor(max_workers=writers+readers) as pool:
            clients=[pool.submit(client,i) for i in range(writers+readers)]
            start=time.perf_counter()
            ready.wait()
            try:
                results=[t.result() for t in clients[:writers]]
            finally:
                writers_done.set()
            results.extend(t.result() for t in clients[writers:])
            elapsed=time.perf_counter()-start
        orders=[t for group,_,_,_ in results[:writers] for t in group]
        quotes=[t for group,_,_,_ in results[writers:] for t in group]
        chart=[t for _,group,_,_ in results[writers:] for t in group]
        personal=[t for _,_,group,_ in results[writers:] for t in group]
        with closing(sqlite3.connect(case.f.db)) as db:
            count,volume=db.execute('SELECT count(*),SUM(quantity) FROM fills').fetchone()
            assert count==len(orders)+len(buyers) and volume==count*1_000_000
        if account_charts:
            final=case.f.api('/klines?source=venue-spot&symbol=ETHUSDT&interval=1d&details=true')
            times=[r[0] for r in final['rows']]
            counts=[owner_count(b,'buy',times) for b in buyers]
            assert sum(counts)==owner_count(maker,'sell',times)==count
            assert counts==[1+len(range(i,writers,len(buyers)))*rounds for i in range(len(buyers))]
        assert case.wallet(maker,'spot','ETH',field='held') == supply - Decimal(count)/100
        assert case.wallet(maker,'spot') == 20 * count
        for buyer,spent in zip(buyers,spends):
            assert case.wallet(buyer,'spot') == capital - spent
            assert case.wallet(buyer,'spot','ETH') == Decimal(spent)/2000
        case.tearDown()
        print(json.dumps({'write_clients':writers,'read_clients':readers,'buyers':buyer_count,'trades':len(orders),'quotes':len(quotes),
            'elapsed_s':round(elapsed,3),'fills_per_s':round(len(orders)/elapsed,1),
            'writer_elapsed_s':round(max(row[3] for row in results[:writers])-start,3),
            'reader_elapsed_s':round(max(row[3] for row in results[writers:])-start,3),
            'orders':stats(orders),'order_book':stats(quotes),**({'chart_reads':len(chart),'candles':stats(chart)} if chart else {}),
            **({'private_reads':len(personal),'account_candles':stats(personal),'per_buyer':counts} if personal else {})},ensure_ascii=False))
    finally:
        case.doClassCleanups()


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--candles',action='store_true',help='also reconcile live candles after each order book read')
    parser.add_argument('--account-chart',action='store_true',help='also reconcile authenticated buyer and maker markers while orders match')
    parser.add_argument('--rounds',type=int,default=20,help='orders or read cycles per client (1–10000)')
    parser.add_argument('--buyers',type=int,default=6,help='separately registered and funded buyer accounts (1–24)')
    parser.add_argument('--read-through',action='store_true',help='keep all readers active until the last writer returns')
    args=parser.parse_args()
    if not 1 <= args.rounds <= 10000 or not 1 <= args.buyers <= 24:
        parser.error('每个客户端可运行 1 至 10000 轮，买方账户数须在 1 至 24 之间')
    main(args.candles or args.account_chart,args.account_chart,args.rounds,args.buyers,args.read_through)
