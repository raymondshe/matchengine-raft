"""Bounded mixed HTTP benchmark on a disposable 20-level book with 30k archived orders."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from decimal import Decimal
import json
import sqlite3
import time
import uuid

from fixture import Instance
from load_market import stats
from test_platform import PlatformCase


def funded_account(case, index):
    for attempt in range(2):
        try:
            token,uid,_=case.user('bbobench'+str(index))
            break
        except AssertionError as error:
            if attempt or 'got 429:' not in str(error):
                raise
            # All clients share the fixture's loopback address. Registration has a
            # five-minute limit independent of the measured trading endpoints.
            next_window=(int(time.time())//300+1)*300+1
            print('Waiting for the next registration window before continuing fixture setup.',flush=True)
            while (remaining:=next_window-time.time())>0:
                time.sleep(min(remaining,10))
    case.f.cmd(token,'sandbox_fund')
    case.move(token,'futures',900)
    return token,uid


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--clients',type=int,choices=(32,64,128),default=32)
    parser.add_argument('--rounds',type=int,default=20)
    args=parser.parse_args()
    if not 1<=args.rounds<=300:
        parser.error('rounds must be between 1 and 300')
    clients,rounds=args.clients,args.rounds
    writers=clients//2
    fills=writers*(rounds+1)
    size=Decimal('.05')
    supply=max(Decimal(20),(fills+1)*size)
    maker_count=int((supply/40).to_integral_value(rounding='ROUND_CEILING'))
    c=PlatformCase()
    c.sandbox=True
    with Instance(sandbox=True) as f:
        c.f=f
        actors=[funded_account(c,i) for i in range(writers+maker_count)]
        for maker,_ in actors[writers:]:
            provided=min(40,supply)
            c.order(maker,'sell',provided,100,sym='SOL',venue='perp',leverage=5)
            supply-=provided
        for level in range(1,20):
            c.order(actors[-1][0],'sell','.1',100+Decimal(level)/10,sym='SOL',venue='perp',leverage=5)
        def take(t):
            return f.cmd(t,'order',venue='perp',symbol='SOL',side='buy',type='limit',priceMatch='OPPONENT_20',
                         timeInForce='IOC',quantity='.05',leverage=5)
        first=[take(t)['id'] for t,_ in actors[:writers]]
        with closing(sqlite3.connect(f.db)) as db, db:
            db.executemany("""INSERT INTO orders(id,uid,venue,symbol,wallet,side,kind,price,quantity,remaining,reserve,lev,intent,state,created)
              VALUES(?,?,'perp','SOL','futures','buy','limit',10000000000,10000000,10000000,0,5,'open','cancelled',1)""",
                ((str(uuid.uuid4()),actors[i%writers][1]) for i in range(30000)))
            plan=lambda query,*args: ' '.join(r[-1] for r in db.execute('EXPLAIN QUERY PLAN '+query,args))
            assert 'PRIMARY KEY' in plan("SELECT price FROM depth_levels WHERE venue='perp' AND symbol=? AND side=? ORDER BY price LIMIT 20",'SOL','sell')
            assert 'order_deadlines_due' in plan('SELECT 1 FROM order_deadlines WHERE active=1 AND good_till_ms<=?',time.time_ns()//1000000)
            assert 'PRIMARY KEY' in plan('SELECT snapshot FROM order_price_matches WHERE order_id=? AND revision IN (0,?)',first[0],1)
        gate=Barrier(clients+1)
        def client(i):
            token=actors[i%writers][0]
            gate.wait(timeout=20)
            samples=[]
            group='fill' if i<writers else 'quote' if i<clients*3//4 else 'receipt'
            for _ in range(rounds):
                start=time.perf_counter()
                if group=='fill':
                    r=take(token)
                    assert r['state']=='filled' and r['filled']=='0.05' and r['pricing']['price']=='101.9'
                elif group=='quote':
                    q=f.api('/market/price-match?symbol=SOL&side=buy&priceMatch=OPPONENT_20')
                    assert q['levels'][0]=='100' and q['levels'][-1]=='101.9'
                else:
                    r=f.api('/orders/receipt?order='+first[i%writers],token)
                    assert r['items'][0]['price']=='100' and r['detail']['pricing']['price']=='101.9'
                    assert r['executionSummary']['averagePrice']=='100' and r['executionSummary']['quoteAmount']=='5'
                samples.append((time.perf_counter()-start)*1000)
            return group,samples
        with ThreadPoolExecutor(clients) as pool:
            jobs=[pool.submit(client,i) for i in range(clients)]
            start=time.perf_counter()
            gate.wait(timeout=20)
            lat={}
            for job in jobs:
                group,samples=job.result()
                lat.setdefault(group,[]).extend(samples)
            seconds=time.perf_counter()-start
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT count(*),sum(quantity) FROM fills').fetchone()==(fills,fills*5_000_000)
            assert db.execute('SELECT count(*) FROM order_price_matches').fetchone()==(fills,)
        f.cli('audit-price-matches')
        c.tearDown()
        requests=clients*rounds
        print(json.dumps(dict(archived=30000,clients=clients,requests=requests,seconds=round(seconds,2),
            mixedRequestsPerSecond=round(requests/seconds,1),timedFills=writers*rounds,depth=20,
            limit='101.9',fillPrice='100',mismatches=0,latency={k:stats(v) for k,v in lat.items()})))


if __name__=='__main__':
    main()
