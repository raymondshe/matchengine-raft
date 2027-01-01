"""Mixed-order and depth fan-out verification on a funded, disposable local spot book."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from threading import Barrier
from test_chart_stream import ChartSocket
from test_platform import PlatformCase
from load_market import stats

def main():
    case=PlatformCase()
    case.setUpClass()
    try:
        maker,_,_=case.user('depthmaker')
        case.credit(maker,12,native=True);case.move(maker,'spot',12,'ETH')
        buyers=[]
        for _ in range(6):
            token,_,_=case.user('depthbuyer')
            case.credit(token,4000);case.move(token,'spot',4000)
            buyers.append(token)
        case.order(maker,'sell',6,2000)
        for i in range(105):
            case.order(maker,'sell','.01',2001+i)
            case.order(buyers[i%6],'buy','.01',1999-i)
        route='/depth?source=venue-spot&symbol=ETHUSDT'
        grouped=route+'&step=100'
        bands=case.f.api(grouped)
        start=case.f.api(route)
        assert len(start['asks'])==len(start['bids'])==100 and start['bidLimitReached'] and start['askLimitReached']
        clients,writers,readers,rounds=128,24,8,20
        with ExitStack() as stack:
            sockets=[stack.enter_context(closing(ChartSocket(case.f.base,path='/api'+(grouped if i%2 else route).replace('/depth?', '/depth/stream?')))) for i in range(clients)]
            for s in sockets:assert s.next('snapshot')['revision']==start['revision']
            ready=Barrier(writers+readers)
            def client(i):
                ready.wait(timeout=20);timings=[];prior=int(start['revision'])
                for _ in range(rounds):
                    then=time.perf_counter()
                    if i<writers:
                        out=case.order(buyers[i%6],'buy','.01',2000)
                        assert out['filled']=='0.01' and out['state']=='filled'
                    else:
                        ref=bands if i%2 else start
                        out=case.f.api(grouped if i%2 else route);rev=int(out['revision'])
                        assert rev>=prior and out['bids']==ref['bids'] and out['asks'][1:]==ref['asks'][1:]
                        assert 0<Decimal(out['asks'][0][1])<=6
                        prior=rev
                    timings.append((time.perf_counter()-then)*1000)
                return timings
            target=Decimal('6')-Decimal(writers*rounds)/100
            def settle(s):
                prior=int(start['revision'])
                while True:
                    msg=s.next('snapshot');rev=int(msg['revision'])
                    ref=bands if msg.get('step') else start
                    assert rev>prior and msg['asks'][1:]==ref['asks'][1:] and msg['bids']==ref['bids']
                    prior=rev
                    if Decimal(msg['asks'][0][1])==target:return time.perf_counter(),msg
            with ThreadPoolExecutor(max_workers=clients) as watching:
                observed=[watching.submit(settle,s) for s in sockets]
                then=time.perf_counter()
                with ThreadPoolExecutor(max_workers=writers+readers) as pool:lat=list(pool.map(client,range(writers+readers)))
                ack=time.perf_counter()
                results=[f.result() for f in observed]
            latest=case.f.api(route)
            final_bands=case.f.api(grouped)
            for _,msg in results:
                final=final_bands if msg.get('step') else latest
                assert all(msg.get(k)==final.get(k) for k in ('revision','bids','asks','bands'))

        with closing(sqlite3.connect(case.f.db)) as db:
            assert db.execute('SELECT count(*),sum(quantity) FROM fills').fetchone()==(writers*rounds,writers*rounds*1000000)
            for side,key,sort in [('buy','bids','DESC'),('sell','asks','ASC')]:
                rows=db.execute(f"SELECT o.price,SUM(o.remaining) FROM orders o JOIN users u ON u.id=o.uid WHERE o.state='open' AND u.frozen=0 AND u.banned=0 AND o.side=? GROUP BY o.price ORDER BY o.price {sort} LIMIT 100",(side,))
                assert [[Decimal(p)/10**8,Decimal(q)/10**8] for p,q in rows]==[[Decimal(p),Decimal(q)] for p,q in latest[key]]
                groups={}
                for p,q in db.execute("SELECT o.price,o.remaining FROM orders o JOIN users u ON u.id=o.uid WHERE o.state='open' AND u.frozen=0 AND u.banned=0 AND o.side=? ORDER BY o.price "+sort,(side,)):
                    step=100*10**8
                    band=(p//step if side=='buy' else (p+step-1)//step)*100
                    groups.setdefault(band,[]).append((Decimal(p)/10**8,Decimal(q)/10**8))
                assert len(groups)==len(final_bands[key])
                for (boundary,values),(price,quantity),info in zip(groups.items(),final_bands[key],final_bands['bands'][key]):
                    assert Decimal(price)==boundary and Decimal(quantity)==sum(q for _,q in values)
                    assert info['count']==len(set(p for p,_ in values)) and Decimal(info['quote'])==sum(p*q for p,q in values)
                    assert (Decimal(info['first']),Decimal(info['last']))==(values[0][0],values[-1][0])
        case.tearDown()
        print(json.dumps(dict(subscribers=clients,grouped_subscribers=clients//2,levels_per_side=100,writers=writers,matched=writers*rounds,readers=readers,reads=readers*rounds,seconds=round(ack-then,3),orders=stats(sum(lat[:writers],[])),depth=stats(sum(lat[writers:],[])),all_caught_up_after_last_ack_ms=round(max(0,max(t for t,_ in results)-ack)*1000,2))))
    finally:case.doClassCleanups()
if __name__=='__main__': main()
