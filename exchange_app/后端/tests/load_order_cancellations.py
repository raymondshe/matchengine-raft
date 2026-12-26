"""Concurrent order cancellations, depth reads and matching on one temporary live ledger."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier

from load_market import stats
from test_platform import PlatformCase


def main():
    c=PlatformCase()
    c.setUpClass()
    clients,per_client,large=48,64,4096
    try:
        f=c.f
        def account(label):
            # Provision through the same registrations as the app, respecting this fixture's five-minute limit.
            try:
                return c.user(label)
            except AssertionError as error:
                if 'got 429' not in str(error): raise
                time.sleep(301 - time.time()%300)
                return c.user(label)
        traders=[]
        for i in range(clients):
            trader,_,_=account('bulk-client-'+str(i))
            c.credit(trader,550);c.move(trader,'spot',450);c.move(trader,'futures',100)
            traders.append(trader)
        whale,wid,_=account('bulk-market-maker')
        c.credit(whale,25000);c.move(whale,'spot',24000);c.move(whale,'futures',1000)
        c.order(whale,'sell','1.152','2000',venue='perp',leverage=5)
        scope={'wallet':'spot','side':'buy','category':'orders','symbol':'ETH'}
        def place(i):
            t=whale if i<large else traders[(i-large)%clients]
            return c.order(t,'buy','.003','1800')['id']
        with ThreadPoolExecutor(24) as pool:
            ids=list(pool.map(place,range(large+clients*per_client)))
        assert len(set(ids))==len(ids)
        with ThreadPoolExecutor(16) as pool:
            previews=list(pool.map(lambda t:f.api('/orders/cancel-all/quote',t,scope),[whale,*traders]))
        assert previews[0]['count']==large and all(q['count']==per_client for q in previews[1:])
        new=c.order(whale,'buy','.005','1801')['id']
        gate=Barrier(33)
        def work(i):
            gate.wait(timeout=12)
            times=[]
            if i<16:
                for j in range(i,clients+1,16):
                    q=previews[j];t=([whale]+traders)[j]
                    at=time.perf_counter()
                    r=f.cmd(t,'cancel_all_orders',nonce=q['id'],authorization=q['authorization'])
                    times.append((time.perf_counter()-at)*1000)
                    assert r['result']['count']==(large if j==0 else per_client)
                    assert r['result']['assets'][0]['released']==('22118.4' if j==0 else '345.6')
                return 'cancel',times
            for _ in range(24):
                at=time.perf_counter()
                if i<24:
                    r=c.order(traders[i],'buy','.006','2000',venue='perp',leverage=10)
                    assert r['state']=='filled'
                else:
                    page=f.api('/depth?source=venue-spot&symbol=ETHUSDT')
                    assert page['source']=='venue-spot'
                times.append((time.perf_counter()-at)*1000)
            return ('fill' if i<24 else 'depth'),times

        pool_start=time.perf_counter()
        with ThreadPoolExecutor(32) as pool:
            jobs=[pool.submit(work,i) for i in range(32)]
            gate.wait(timeout=12)
            results=[j.result() for j in jobs]
        seconds=time.perf_counter()-pool_start
        out={kind:stats([t for k,row in results if k==kind for t in row]) for kind in ('fill','depth','cancel')}
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM orders WHERE venue='spot' AND state='cancelled'").fetchone()[0]==len(ids)
            assert db.execute("SELECT id FROM orders WHERE venue='spot' AND state='open'").fetchall()==[(new,)]
            assert db.execute("SELECT COUNT(*) FROM fills WHERE venue='perp'").fetchone()[0]==192
            assert db.execute("SELECT SUM(held) FROM wallets WHERE wallet='spot' AND asset='USDT'").fetchone()[0]==900500000
            assert db.execute('SELECT count(*),sum(order_hold+plan_hold) FROM order_cancel_items').fetchone()==(len(ids),len(ids)*540000000)
            assert db.execute('SELECT COUNT(*) FROM order_cancel_batches').fetchone()[0]==clients+1
            assert db.execute("SELECT count(*) FROM movements WHERE reason='批量撤单解冻'").fetchone()[0]==clients+1
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
            for q,idx in [
                ("SELECT seq FROM orders WHERE uid='owner' AND wallet='spot' AND symbol='ETH' AND side='buy' AND state='open'",'order_cancel_open'),
                ("SELECT seq FROM spot_plans WHERE uid='owner' AND wallet='spot' AND symbol='ETH' AND side='buy' AND state IN ('armed','queued','working')",'order_cancel_spot'),
                ("SELECT seq FROM order_cancel_items WHERE batch=1 AND seq<9 ORDER BY seq DESC LIMIT 20",'order_cancel_page')
            ]:
                assert idx in str(db.execute('EXPLAIN QUERY PLAN '+q).fetchall())
        after=None;seen=set();page_times=[]
        while True:
            q='?limit=100'+('&before='+after if after else '')
            started=time.perf_counter()
            page=f.api('/orders/cancel-all/'+previews[0]['id']+q,whale)
            page_times.append((time.perf_counter()-started)*1000)
            assert page['result']['count']==large
            assert page['result']['assets']==[{'asset':'USDT','released':'22118.4','repaid':'0','available':'22118.4'}]
            items={i['order'] for i in page['items']}
            assert not (seen & items);seen|=items
            after=page['next']
            if not after:break
        assert seen==set(ids[:large])
        out['receipt_page']=stats(page_times)
        f.cli('audit-cancel-orders');c.tearDown()
        print(json.dumps(dict(clients=32,owners=clients+1,cancelled_orders=len(ids),batches=len(previews),largest=large,
          largest_ack_ms=round(results[0][1][0],2),perpetual_fills=192,depth_reads=192,elapsed_s=round(seconds,3),
          cancelled_per_s=round(len(ids)/seconds),receipt_pages=len(page_times),remaining_spot_reserve='9.005',mismatches=0,latency=out)))
    finally:c.doClassCleanups()


if __name__=='__main__':
    main()
