"""Exercise per-user risk reads, order writers and indexed liquidation on a funded temporary ledger."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier
from urllib.parse import urlencode
from urllib.request import Request, urlopen

from test_platform import PlatformCase
from load_market import stats

LOTS, WRITERS, READERS, ROUNDS = 20_000, 24, 8, 20

def main():
    case=PlatformCase();case.setUpClass()
    try:
        def account(label,amount):
            t,uid,_=case.user(label);case.credit(t,amount);case.move(t,'futures',amount)
            return t,uid
        a,ai=account('deepbooklong',65000);b,bi=account('deepbookshort',65000)
        seller,_=account('marketshort',4000);buyers=[account('parallelrisk',400)[0] for _ in range(6)]
        f=dict(sym='BTC',venue='perp')
        size=Decimal(LOTS)/10000
        case.order(a,'buy',size,60000,leverage=2,**f)
        case.order(b,'sell',size,60000,leverage=2,**f)
        cid=case.me(a)['contracts'][0]['id']
        def snap(token,**params):
            return case.f.api('/positions/risk?'+urlencode(dict(symbol='BTCUSDT',**params)),token)
        case.f.stop()
        # Split a funded lot into equal legacy lots without changing either party's total
        # quantity or collateral. Trading and liquidation still use the normal Rust processes.
        with closing(sqlite3.connect(case.f.db)) as db,db:
            original=db.execute('SELECT quantity,long_margin,short_margin FROM contracts WHERE id=?',(cid,)).fetchone()
            unit=tuple(n//LOTS for n in original)
            assert tuple(n*LOTS for n in unit)==original
            db.execute('UPDATE contracts SET quantity=?,long_margin=?,short_margin=? WHERE id=?',(*unit,cid))
            db.executemany("""INSERT INTO contracts(id,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,created)
                 SELECT ?,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,created FROM contracts WHERE id=?""",
                           [(f'archived-risk-{n:06}',cid) for n in range(1,LOTS)])
            assert db.execute("SELECT SUM(quantity),SUM(long_margin),SUM(short_margin) FROM contracts WHERE state='open'").fetchone()==original
        order_start=time.perf_counter();case.f.start();restart=time.perf_counter()-order_start
        mobile={}
        for path in ['/me','/me?positions=paged','/positions/history?state=open&limit=20']:
            latencies=[]
            for _ in range(4):
                req=Request(case.f.base+'/api'+path,headers=case.f.request_headers(path,'GET',token=a))
                started=time.perf_counter()
                with urlopen(req,timeout=15) as response:raw=response.read()
                latencies.append(round((time.perf_counter()-started)*1000,2))
                result=json.loads(raw)
                if path=='/me':assert len(result['contracts'])==LOTS
                elif path.startswith('/me?'):assert result['contracts']==[] and result['positionSummary']=={'open':LOTS,'unrealized':'0'}
                else:assert len(result['items'])==20 and all(p['buyer']==ai and p['closeable']=='0.0001' for p in result['items'])
            mobile[path]={'bytes':len(raw),'first_ms':latencies[0],'repeat_ms':latencies[1:]}
        assert mobile['/me?positions=paged']['bytes']*50 < mobile['/me']['bytes']
        with closing(sqlite3.connect(case.f.db)) as db:
            assert db.execute('SELECT COUNT(*) FROM position_risk_bounds WHERE ready=1').fetchone()==(LOTS,)
            for col,op,idx in [('long_price','>=','position_risk_long'),('short_price','<=','position_risk_short')]:
                plan=db.execute(f'EXPLAIN QUERY PLAN SELECT id FROM position_risk_bounds WHERE ready=1 AND symbol=? AND {col}{op}?',('BTC',60000*10**8)).fetchall()
                assert any('SEARCH' in r[3] and idx in r[3] for r in plan),plan
            assert db.execute("SELECT COUNT(*) FROM position_risk_bounds WHERE symbol='BTC' AND (long_price>=? OR short_price<=?)",(54000*10**8,54000*10**8)).fetchone()==(0,)
        page=snap(a,limit=100);seen=set();pages=0
        while True:
            assert page['count']==LOTS
            for row in page['positions']:
                assert row['side']=='long' and row['quantity']=='0.0001' and row['margin']=='3' and row['id'] not in seen
                seen.add(row['id'])
            pages+=1
            if not page['next']:break
            page=snap(a,before=page['next'],limit=100)
        assert len(seen)==LOTS
        case.order(seller,'sell',Decimal(WRITERS*ROUNDS)/10000,60000,leverage=3,**f)
        gate=Barrier(WRITERS+READERS+1)
        def client(i):
            gate.wait(timeout=15);times=[]
            for j in range(ROUNDS):
                start=time.perf_counter()
                if i<WRITERS:
                    assert case.order(buyers[i%len(buyers)],'buy','.0001',60000,leverage=5,**f)['state']=='filled'
                else:
                    token=a if i%2 else b
                    scope=snap(token,limit=20,selected=cid)
                    assert scope['count']==LOTS and len(scope['positions'])==20 and scope['selected']['id']==cid
                    assert scope['selected']['valuation']['maintenance']=='0.03'
                    assert all(row['side']==('long' if token==a else 'short') for row in scope['positions'])
                times.append((time.perf_counter()-start)*1000)
            return times
        with ThreadPoolExecutor(max_workers=WRITERS+READERS) as pool:
            tasks=[pool.submit(client,i) for i in range(WRITERS+READERS)]
            start=time.perf_counter();gate.wait()
            delays=[t.result() for t in tasks];duration=time.perf_counter()-start
        focus,_=account('markedliquidation',1000)
        case.order(focus,'buy','.05',60000,leverage=10,**f)
        case.order(seller,'sell','.05',60000,leverage=5,**f)
        focus_id=snap(focus)['selected']['id']
        start=time.perf_counter();case.f.prices['BTC']=54000
        with closing(sqlite3.connect(case.f.db)) as db:
            end=start+35
            while time.perf_counter()<end:
                state=db.execute('SELECT state FROM contracts WHERE id=?',(focus_id,)).fetchone()
                if state==('liquidated',):
                    finished_ms=time.time_ns()//1_000_000
                    break
                time.sleep(.01)
            else:
                raise AssertionError('funded lot was not settled after the price change')
            sample=db.execute("SELECT MIN(observed_ms) FROM mark_samples WHERE symbol='BTC' AND price=?",
                              (54000*10**8,)).fetchone()[0]
        elapsed=time.perf_counter()-start
        assert sample is not None and 0<=finished_ms-sample and snap(focus)['count']==0
        assert snap(a)['count']==LOTS and snap(b)['count']==LOTS
        with closing(sqlite3.connect(case.f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM contracts WHERE state='liquidated'").fetchone()==(1,)
            assert db.execute("SELECT COUNT(*) FROM position_risk_bounds WHERE ready=1").fetchone()==(LOTS+WRITERS*ROUNDS,)
        case.tearDown()
        print(json.dumps(dict(funded_lots=LOTS,verified_pages=pages,mobile_reads=mobile,index_restart_s=round(restart,3),writers=WRITERS,
            fills=WRITERS*ROUNDS,readers=READERS,private_reads=READERS*ROUNDS,elapsed_s=round(duration,3),
            risk_read=stats([x for group in delays[WRITERS:] for x in group]),order=stats([x for group in delays[:WRITERS] for x in group]),
            provider_change_to_settlement_s=round(elapsed,3),sample_to_observed_settlement_ms=finished_ms-sample,
            liquidations=1)))
    finally:case.doClassCleanups()

if __name__=='__main__':main()
