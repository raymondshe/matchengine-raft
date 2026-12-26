"""Funded local replay: 20,000 conditional exits, concurrent fills and a two-source trigger burst."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection
from threading import Barrier
from urllib.parse import urlencode, urlsplit

from load_market import stats
from test_platform import PlatformCase

LOTS, PER_SOURCE, WRITERS, READERS, ROUNDS = 20_000, 100, 24, 8, 20


def main():
    case=PlatformCase();case.setUpClass()
    try:
        def funded(name,cash):
            t,uid,_=case.user(name);case.credit(t,cash);case.move(t,'futures',cash)
            return t,uid
        a,uid=funded('exitarchivelong',65000);b,_=funded('exitarchiveshort',65000)
        seller,_=funded('exitliquidbook',4000);buyers=[funded('exitwriters',800)[0] for _ in range(6)]
        f=dict(sym='BTC',venue='perp')
        case.order(a,'buy','2',60000,leverage=2,**f);case.order(b,'sell','2',60000,leverage=2,**f)
        original=case.f.api('/positions/risk?symbol=BTCUSDT',a)['selected']['id']
        ids=[original]+[f'exit-legacy-{i:05}' for i in range(1,LOTS)]
        case.f.stop()
        with closing(sqlite3.connect(case.f.db)) as db,db:
            terms=db.execute('SELECT quantity,long_margin,short_margin FROM contracts WHERE id=?',(original,)).fetchone()
            unit=tuple(v//LOTS for v in terms);assert tuple(v*LOTS for v in unit)==terms
            db.execute('UPDATE contracts SET quantity=?,long_margin=?,short_margin=? WHERE id=?',(*unit,original))
            db.executemany("INSERT INTO contracts(id,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,created) SELECT ?,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,created FROM contracts WHERE id=?",((id,original) for id in ids[1:]))
            assert db.execute('SELECT SUM(quantity),SUM(long_margin),SUM(short_margin) FROM contracts').fetchone()==terms
        case.f.start();port=urlsplit(case.f.base).port
        def place(worker):
            with closing(HTTPConnection('127.0.0.1',port,timeout=20)) as http:
                for i in range(worker,LOTS,WRITERS):
                    working='mark' if i%2==0 else 'contract'
                    price=(61000 if working=='mark' else 60500) if i<2*PER_SOURCE else 68500
                    body=dict(kind='position_exit',contract=ids[i],symbol='BTC',workingType=working,sizeMode='all',takeProfit={'trigger':str(price),'execution':'market'},stopLoss={'trigger':'45000','execution':'market'})
                    raw=json.dumps(body).encode()
                    http.request('POST','/api/command',raw,case.f.request_headers('/command','POST',raw,a,f'funded-plan-replay-{i:08}'))
                    res=http.getresponse();data=json.load(res);assert res.status==200 and data['state']=='armed',(res.status,data.get('error'))
        start=time.perf_counter()
        with ThreadPoolExecutor(max_workers=WRITERS) as pool:list(pool.map(place,range(WRITERS)))
        setup=time.perf_counter()-start
        # Persist both trigger sources across a restart, with a distinct authenticated history page per cursor.
        case.f.stop();case.f.start();seen=set();before=None;pages=0
        while True:
            params={'limit':100};pages+=1
            if before:params['before']=before
            page=case.f.api('/positions/exits?'+urlencode(params),a)
            for row in page['items']:
                assert row['state']=='armed' and row['contract'] not in seen;seen.add(row['contract'])
            before=page['next']
            if not before:break
        assert seen==set(ids) and pages==200
        with closing(sqlite3.connect(case.f.db)) as db:
            for col,op,index in [('high_trigger','<=','exit_upper'),('low_trigger','>=','exit_lower')]:
                plan=db.execute(f"EXPLAIN QUERY PLAN SELECT seq FROM exit_plans WHERE state='armed' AND symbol=? AND working=? AND {col}{op}?",('BTC','mark',60_000*10**8)).fetchall()
                assert any('SEARCH' in r[3] and index in r[3] for r in plan),plan
        case.order(seller,'sell','.048',60000,leverage=3,**f)
        gate=Barrier(WRITERS+READERS+1)
        def client(i):
            gate.wait(timeout=20);delays=[]
            for n in range(ROUNDS):
                t=time.perf_counter()
                if i<WRITERS:assert case.order(buyers[i%6],'buy','.0001',60000,leverage=3,**f)['state']=='filled'
                elif i%2:
                    page=case.f.api('/positions/exits?limit=20',a)
                    assert len(page['items'])==20 and all(r['state']=='armed' for r in page['items'])
                else:
                    row=case.f.api('/positions/risk?'+urlencode(dict(symbol='BTCUSDT',limit=20,selected=ids[i+n])),a)
                    assert row['count']==LOTS and row['selected']['id']==row['exitPlan']['contract']==ids[i+n]
                delays.append((time.perf_counter()-t)*1000)
            return delays
        with ThreadPoolExecutor(max_workers=WRITERS+READERS) as pool:
            tasks=[pool.submit(client,i) for i in range(WRITERS+READERS)];start=time.perf_counter();gate.wait();times=[j.result() for j in tasks];duration=time.perf_counter()-start
        # The mark exits sell into this order. Their fills are the only source that can activate the trade exits.
        bid=case.order(buyers[0],'buy','.02',60500,leverage=2,**f)['id']
        case.f.prices['BTC']=61000
        with closing(sqlite3.connect(case.f.db)) as db:
            deadline=time.monotonic()+35
            while time.monotonic()<deadline:
                sample=db.execute("SELECT MIN(observed_ms) FROM mark_samples WHERE symbol='BTC' AND price=?",(61000*10**8,)).fetchone()[0]
                if sample is not None:
                    run=db.execute("SELECT stage,slices FROM perp_risk_runs WHERE symbol='BTC' AND observed_ms=?",(sample,)).fetchone()
                    if run and run[0]=='done':break
                time.sleep(.01)
            else:raise AssertionError('funded mark and trade conditions did not finish clearing')
            assert run[1]>1,run
            lag=time.time_ns()//1_000_000-sample
            assert db.execute("SELECT working,COUNT(*),COUNT(DISTINCT order_id) FROM exit_plans WHERE state='triggered' GROUP BY working ORDER BY working").fetchall()==[('contract',PER_SOURCE,PER_SOURCE),('mark',PER_SOURCE,PER_SOURCE)]
            assert db.execute("SELECT COUNT(*) FROM exit_plans WHERE state='armed'").fetchone()==(LOTS-2*PER_SOURCE,)
            assert db.execute('SELECT COUNT(*),SUM(quantity) FROM fills WHERE buy=?',(bid,)).fetchone()==(2*PER_SOURCE,2*PER_SOURCE*10000)
            assert db.execute("SELECT COUNT(*) FROM contracts WHERE state='open' AND buyer=?",(uid,)).fetchone()==(LOTS-2*PER_SOURCE,)
            assert db.execute("SELECT COUNT(*) FROM exit_plans e JOIN fills f ON f.seq=e.observed_seq WHERE e.working='contract' AND f.buy=? AND f.price=e.observed_price AND f.created*1000+f.subsecond_ms=e.observed_ms",(bid,)).fetchone()==(PER_SOURCE,)
            assert db.execute("SELECT COUNT(*) FROM exit_plans WHERE state='triggered' AND working='mark' AND observed_ms=? AND observed_price=?",(sample,61000*10**8)).fetchone()==(PER_SOURCE,)
        case.tearDown()
        print(json.dumps(dict(funded_lots=LOTS,armed_through_http=LOTS,placement_s=round(setup,3),history_pages=pages,writers=WRITERS,
            fill_count=WRITERS*ROUNDS,readers=READERS,private_reads=READERS*ROUNDS,concurrent_s=round(duration,3),
            order=stats([v for group in times[:WRITERS] for v in group]),reads=stats([v for group in times[WRITERS:] for v in group]),
            mark_exits=PER_SOURCE,trade_exits=PER_SOURCE,sample_to_observed_commit_ms=lag,still_armed=LOTS-2*PER_SOURCE)))
    finally:case.doClassCleanups()

if __name__=='__main__':main()
