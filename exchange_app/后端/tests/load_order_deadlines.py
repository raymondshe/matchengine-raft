"""Simultaneous perpetual expiry, real counterparty fills and private/public reads on a disposable ledger."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
import json
import sqlite3
import time
import uuid

from fixture import Instance
from load_market import stats
from test_platform import PlatformCase


def main():
    c=PlatformCase()
    c.sandbox=True
    with Instance(sandbox=True) as f:
        c.f=f
        traders=[]
        for i in range(17):
            t,uid,_=c.user('expiry-load-'+str(i))
            f.cmd(t,'sandbox_fund')
            c.move(t,'futures',900)
            traders.append((t,uid))
        deadline=(int(time.time())+1800)*1000
        opens=512
        symbol=dict(sym='SOL',venue='perp',leverage=5)
        def place(i):
            t,_=traders[i%16]
            r=c.order(t,'buy','.1',95,timeInForce='GTD',goodTillDate=deadline,**symbol)
            assert r['state']=='open'
            return r['id']
        with ThreadPoolExecutor(32) as pool:
            orders=list(pool.map(place,range(opens)))
        assert len(set(orders))==opens
        c.order(traders[-1][0],'sell','26',100,**symbol)
        # A populated history must not become the expiry worker's scan input.
        archive=30000
        with closing(sqlite3.connect(f.db)) as db, db:
            db.executemany("""INSERT INTO orders(id,uid,venue,symbol,wallet,side,kind,price,quantity,remaining,reserve,lev,intent,state,created)
                VALUES(?,?,'perp','BTC','futures','buy','limit',6000000000000,100000,100000,0,5,'open','cancelled',1)""",
                ((str(uuid.uuid4()),traders[i%16][1]) for i in range(archive)))
            query='SELECT o.* FROM order_deadlines d JOIN orders o ON o.id=d.order_id WHERE d.active=1 AND d.good_till_ms<=?'
            def plan(sql,args):
                return ' '.join(x[-1] for x in db.execute('EXPLAIN QUERY PLAN '+sql,args))
            sort=' ORDER BY d.good_till_ms,d.order_id LIMIT 64'
            assert 'order_deadlines_due' in plan(query+sort,(deadline,))
            assert 'order_deadlines_owner_due' in plan(query+' AND d.owner=?'+sort,(deadline,traders[0][1]))
            # Compress this load fixture's idle period. run_order_deadline.py verifies the full duration.
            cutoff=(int(time.time())+3)*1000
            db.execute('UPDATE order_deadlines SET good_till_ms=?',(cutoff,))
            db.execute("UPDATE commands SET result=json_set(result,'$.goodTillDate',?) WHERE json_extract(result,'$.timeInForce')='GTD'",(cutoff,))
        gate=Barrier(33)
        def load(i):
            t,_=traders[i%16]
            gate.wait(timeout=15)
            samples=[]
            for j in range(32):
                start=time.perf_counter()
                if i<16:
                    r=c.order(t,'buy','.05',100,timeInForce='IOC',**symbol)
                    assert r['filled']=='0.05'
                    key='fill'
                elif i<24:
                    r=f.api('/orders/receipt?order='+orders[i%16+j*16],t)
                    assert r['detail']['goodTillDate']==cutoff
                    key='privateReceipt'
                else:
                    r=f.api('/market?venue=perp&symbol=SOL')
                    assert r['rules']['goodTillDate']['precisionMs']==1000
                    key='market'
                samples.append((time.perf_counter()-start)*1000)
            return key,samples
        with ThreadPoolExecutor(32) as pool:
            jobs=[pool.submit(load,i) for i in range(32)]
            time.sleep(max(0,(cutoff-time.time_ns()//1000000-100)/1000))
            start=time.perf_counter()
            gate.wait(timeout=15)
            latency={}
            for job in jobs:
                key,items=job.result()
                latency.setdefault(key,[]).extend(items)
        elapsed=time.perf_counter()-start
        with closing(sqlite3.connect(f.db)) as db:
            expired,returned,lag=db.execute('SELECT count(*),sum(released),max(expired_ms-good_till_ms) FROM order_deadlines WHERE expired_ms IS NOT NULL').fetchone()
            assert expired==opens and returned==opens*190000000
            assert db.execute("SELECT COUNT(*) FROM fills WHERE venue='perp'").fetchone()[0]==512
            assert db.execute("SELECT COUNT(*) FROM movements WHERE reason='合约限价委托按时到期'").fetchone()[0]==opens
        f.cli('audit-order-deadlines')
        c.tearDown()
        print(json.dumps(dict(clients=32,archive=archive,datedOrders=opens,concurrentFills=512,elapsedSec=round(elapsed,3),
                              latestSettlementLagMs=lag,releasedUsdt=returned/10**8,latency={k:stats(v) for k,v in latency.items()},mismatches=0)))


if __name__=='__main__':
    main()
