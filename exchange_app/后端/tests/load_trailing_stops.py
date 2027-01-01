"""Funded BTC lots, shared moving stops and concurrent binding-device HTTP clients."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection
from threading import Barrier
from urllib.parse import urlsplit

from load_market import stats
from test_platform import PlatformCase

LOTS, TIGHT, WRITERS, READERS, ROUNDS = 20_000, 100, 24, 8, 12


def main():
    c = PlatformCase()
    c.setUpClass()
    try:
        def funded(label, cash):
            token, owner, _ = c.user(label)
            c.credit(token, cash)
            c.move(token, 'futures', cash)
            return token, owner

        a, owner = funded('tracking-long', 65000)
        b, _ = funded('tracking-short', 65000)
        flow, _ = funded('tracking-flow', 5000)
        makers = [funded('tracking-maker',2000)[0] for _ in range(4)]
        def order(token,side,size,price,sym='BTC'):
            return c.order(token,side,size,price,sym=sym,venue='perp',leverage=2)
        order(a,'buy','2',60000)
        order(b,'sell','2',60000)
        original = c.f.api('/positions/risk?symbol=BTCUSDT',a)['selected']['id']
        ids = [original] + [f'trailing-lot-{i:05}' for i in range(1,LOTS)]
        c.f.stop()
        with closing(sqlite3.connect(c.f.db)) as db, db:
            sums='SUM(quantity),SUM(long_margin),SUM(short_margin)'
            total=db.execute('SELECT '+sums+' FROM contracts').fetchone()
            unit=tuple(n//LOTS for n in total)
            db.execute('UPDATE contracts SET quantity=?,long_margin=?,short_margin=? WHERE id=?',(*unit,original))
            db.executemany("INSERT INTO contracts(id,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,created) SELECT ?,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,created FROM contracts WHERE id=?",((lot,original) for lot in ids[1:]))
            assert db.execute('SELECT '+sums+' FROM contracts').fetchone()==total
        c.f.start()
        port=urlsplit(c.f.base).port
        def enroll(worker):
            with closing(HTTPConnection('127.0.0.1',port,timeout=30)) as http:
                for i in range(worker,LOTS,WRITERS):
                    payload=dict(kind='position_exit',strategy='trailing',contract=ids[i],symbol='BTC',sizeMode='all',
                                 workingType='contract',callbackRate='1' if i<TIGHT else '10',
                                 activationPrice='60200' if i<TIGHT else None)
                    raw=json.dumps(payload).encode()
                    http.request('POST','/api/command',raw,c.f.request_headers('/command','POST',raw,a,f'trailing-enrollment-{i:06}'))
                    resp=http.getresponse(); body=json.load(resp)
                    assert resp.status==200 and body['owner']==owner and body['contract']==ids[i],(resp.status,body.get('error'))
        start=time.perf_counter()
        with ThreadPoolExecutor(WRITERS) as pool: list(pool.map(enroll,range(WRITERS)))
        setup=time.perf_counter()-start
        c.f.stop();c.f.start()
        def trade(price):
            order(makers[0],'buy','.0001',price)
            order(flow,'sell','.0001',price)
        trade(60200)
        with closing(sqlite3.connect(c.f.db)) as db, db:
            assert db.execute('SELECT count(*) FROM trailing_bands').fetchone()==(2,)
            assert db.execute('SELECT count(*) FROM trailing_terms WHERE band IS NOT NULL').fetchone()==(LOTS,)
            for sql,idx in [
                ("SELECT plan_seq FROM trailing_terms WHERE symbol='BTC' AND working='contract' AND is_long=1 AND active=1 AND band IS NULL AND activation<=1",'trailing_activation'),
                ("SELECT id FROM trailing_bands WHERE symbol='BTC' AND working='contract' AND is_long=1 AND extreme<1",'trailing_extreme'),
                ("SELECT t.plan_seq FROM trailing_bands b CROSS JOIN trailing_terms t ON t.band=b.id WHERE b.symbol='BTC' AND b.working='contract' AND b.is_long=1 AND b.stop>=1",'trailing_stop')]:
                plan=str(db.execute('EXPLAIN QUERY PLAN '+sql).fetchall())
                assert idx in plan,plan
            # Count writes during favourable observations after all lots have activated.
            db.executescript("""CREATE TABLE load_writes(terms INTEGER,bands INTEGER);
                INSERT INTO load_writes VALUES(0,0);
                CREATE TRIGGER load_terms AFTER UPDATE ON trailing_terms BEGIN UPDATE load_writes SET terms=terms+1; END;
                CREATE TRIGGER load_bands AFTER UPDATE ON trailing_bands BEGIN UPDATE load_writes SET bands=bands+1; END;""")
        order(flow,'sell','1.44',2000,'ETH')
        gate=Barrier(WRITERS+READERS+1)
        def client(worker):
            times=[];gate.wait(timeout=25)
            for n in range(ROUNDS):
                start=time.perf_counter()
                if worker<WRITERS:
                    assert order(makers[worker%4],'buy','.005',2000,'ETH')['state']=='filled'
                else:
                    selected=ids[worker+n]
                    row=c.f.api('/positions/risk?symbol=BTCUSDT&selected='+selected,a)['trailingPlan']
                    assert row['contract']==selected and row['state']=='armed' and row['trailing']['stopPrice']
                times.append((time.perf_counter()-start)*1000)
            return times
        with ThreadPoolExecutor(WRITERS+READERS) as pool:
            tasks=[pool.submit(client,i) for i in range(WRITERS+READERS)]
            start=time.perf_counter();gate.wait()
            for price in range(60220,61001,20):trade(price)
            delays=[t.result() for t in tasks]
            mixed=time.perf_counter()-start
        with closing(sqlite3.connect(c.f.db)) as db, db:
            writes=db.execute('SELECT terms,bands FROM load_writes').fetchone()
            assert writes==(0,80),writes
            db.executescript('DROP TRIGGER load_terms; DROP TRIGGER load_bands; DROP TABLE load_writes;')
        order(makers[1],'buy','.01',60300)
        start=time.perf_counter();trade(60390);burst=time.perf_counter()-start
        with closing(sqlite3.connect(c.f.db)) as db:
            assert db.execute("SELECT count(*) FROM exit_plans WHERE state='armed'").fetchone()==(LOTS-TIGHT,)
            assert db.execute("""SELECT count(*),sum(o.quantity-o.remaining) FROM exit_plans p JOIN orders o ON o.id=p.order_id
                WHERE p.uid=? AND p.leg='trailingStop' AND p.observed_price=6039000000000 AND o.state='filled'""",(owner,)).fetchone()==(TIGHT,1_000_000)
            assert db.execute('SELECT count(*) FROM trailing_bands').fetchone()==(1,)
            assert db.execute('SELECT count(*) FROM trailing_terms WHERE final_stop=6039000000000').fetchone()==(TIGHT,)
            assert not db.execute('PRAGMA foreign_key_check').fetchone()
        c.tearDown()
        print(json.dumps(dict(lots=LOTS,enrollment_seconds=round(setup,3),writers=WRITERS,readers=READERS,
            concurrent_fills=WRITERS*ROUNDS,private_reads=READERS*ROUNDS,shared_price_updates=40,
            band_writes=writes[1],individual_stop_writes=writes[0],mixed_seconds=round(mixed,3),
            fills_ms=stats([t for group in delays[:WRITERS] for t in group]),
            read_ms=stats([t for group in delays[WRITERS:] for t in group]),closed=TIGHT,still_armed=LOTS-TIGHT,
            trigger_pair_to_final_ack_ms=round(burst*1000,2))))
    finally:
        c.doClassCleanups()

if __name__=='__main__':main()
