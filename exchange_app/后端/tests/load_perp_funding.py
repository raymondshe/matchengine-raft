"""Settle a real HTTP-generated position book while other clients submit trades and read their wallet histories."""
import argparse
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier
from load_market import stats
from test_platform import PlatformCase
from test_perp_funding import S, SLOTS, WINDOW, clock, prepare_window

class FundingLoad(PlatformCase):
    sandbox=True

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--split-lots',action='store_true',help='split each funded fill into 30 valid lot steps, preserving collateral')
    split=30 if parser.parse_args().split_lots else 1
    fee='0.0015' if split==30 else '0.045'
    count=32*32*split
    case=FundingLoad()
    case.setUpClass()
    f=case.f
    clients,per_client=32,32
    try:
        def fund(label):
            t,uid,_=case.user(label)
            f.cmd(t,'sandbox_fund');case.move(t,'futures',900)
            return t,uid
        maker,mid=fund('funding-depth')
        users=[fund('funding-participant-'+str(i)) for i in range(clients)]
        for group,side,other in [(users[:16],'buy','sell'),(users[16:],'sell','buy')]:
            case.order(maker,other,'1.536','2000',venue='perp',leverage=10)
            def open_positions(acc):
                for _ in range(per_client):
                    assert case.order(acc[0],side,'.003','2000',venue='perp',leverage=10)['state']=='filled'
            with ThreadPoolExecutor(len(group)) as pool: list(pool.map(open_positions,group))
        # Force half of the payer lots to use exactly their isolated collateral.
        for t,_ in users[:16]: case.move(t,'funding','880.8',source='futures')
        case.order(maker,'sell','9.6','100',sym='SOL',venue='perp',leverage=10)
        if split>1:
            with closing(sqlite3.connect(f.db)) as db,db:
                db.execute('BEGIN IMMEDIATE')
                db.execute("CREATE TEMP TABLE funding_source AS SELECT * FROM contracts WHERE state='open' AND symbol='ETH'")
                assert db.execute("SELECT COUNT(*) FROM funding_source").fetchone()==(1024,)
                assert db.execute("SELECT COUNT(*) FROM funding_source WHERE quantity%30 OR long_margin%30 OR short_margin%30").fetchone()==(0,)
                db.execute("UPDATE contracts SET quantity=quantity/30,long_margin=long_margin/30,short_margin=short_margin/30 WHERE id IN (SELECT id FROM funding_source)")
                db.execute('''WITH RECURSIVE part(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM part WHERE n<29)
                    INSERT INTO contracts(id,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,created)
                    SELECT id||'.'||n,symbol,buyer,seller,quantity/30,entry,long_margin/30,short_margin/30,state,created
                    FROM funding_source CROSS JOIN part''')
                db.execute('''WITH RECURSIVE part(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM part WHERE n<29)
                    INSERT INTO position_margin_terms SELECT t.contract_id||'.'||n,t.long_leverage,t.short_leverage,t.long_floor,t.short_floor
                    FROM funding_source c JOIN position_margin_terms t ON t.contract_id=c.id CROSS JOIN part''')
            def indexed():
                with closing(sqlite3.connect(f.db)) as db:
                    return db.execute("SELECT count(*) FROM position_risk_bounds WHERE ready=0").fetchone()==(0,)
            case.wait_for(indexed,45)
        gate=Barrier(33)
        def work(i):
            t,_=users[i];latencies=[]
            gate.wait(timeout=30)
            for _ in range(12):
                tick=time.perf_counter()
                if i<16:
                    r=f.api('/funding/payments?symbol=ETH&limit=100',t)
                    assert len(r['items']) in (0,min(100,per_client*split))
                    assert all(v['income']=='-'+fee and v['fromMargin']==fee for v in r['items'])
                else:
                    assert case.order(t,'buy','.05','100',sym='SOL',venue='perp',leverage=10)['state']=='filled'
                latencies.append(1000*(time.perf_counter()-tick))
            return latencies
        with ThreadPoolExecutor(32) as pool:
            jobs=[pool.submit(work,i) for i in range(32)]
            end=clock()//WINDOW*WINDOW
            with closing(sqlite3.connect(f.db)) as db, db:
                db.execute('BEGIN IMMEDIATE')
                assert db.execute("UPDATE contracts SET created=? WHERE symbol='ETH' AND state='open'",(end//1000-100,)).rowcount==count
                prepare_window(db,'ETH',end,[1_000_000]*SLOTS,2000)
            start=time.perf_counter()
            gate.wait(timeout=30)
            while not (r:=f.api('/funding/periods?symbol=ETH')['items']):
                assert time.perf_counter()-start<45
                time.sleep(.003)
            visible=1000*(time.perf_counter()-start)
            period=r[0]['seq']
            assert r[0]['paid']=='46.08' and r[0]['contracts']==count and r[0]['shortfall']=='0'
            lat=[j.result() for j in jobs]
        audit_at=time.perf_counter()
        audit=f.api('/funding/reconciliation?period='+period,case.admin)
        audit_ms=round(1000*(time.perf_counter()-audit_at),2)
        assert (audit['mismatches'],audit['samples'],audit['receipts'],audit['movements'],audit['paid'])==(0,SLOTS,count,count*2,'46.08')
        cursor=None;seen=set()
        while True:
            r=f.api('/funding/payments?scope=platform&symbol=ETH&limit=100'+('&before='+cursor if cursor else ''),case.admin)
            for row in r['items']:
                assert row['ref'] not in seen and row['paid']==fee
                seen.add(row['ref'])
            cursor=r['next']
            if not cursor:break
        assert len(seen)==count
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*),SUM(free_delta+held_delta) FROM movements WHERE reason IN ('永续资金费支出','永续资金费收入')").fetchone()==(count*2,0)
            assert db.execute("SELECT SUM(from_free),SUM(from_margin) FROM perp_funding_payments").fetchone()==(int(Decimal('23.04')*S),int(Decimal('23.04')*S))
            for _,uid in [*users,(maker,mid)]:
                collateral=db.execute("""SELECT COALESCE(SUM(CASE WHEN buyer=? THEN long_margin ELSE short_margin END),0)
                    FROM contracts WHERE state='open' AND (buyer=? OR seller=?)""",(uid,uid,uid)).fetchone()[0]
                reserve=db.execute("SELECT COALESCE(SUM(reserve),0) FROM orders WHERE state='open' AND wallet='futures' AND uid=?",(uid,)).fetchone()[0]
                wallet=db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='futures' AND asset='USDT'",(uid,)).fetchone()
                journal=db.execute("SELECT SUM(free_delta),SUM(held_delta) FROM movements WHERE uid=? AND wallet='futures' AND asset='USDT'",(uid,)).fetchone()
                assert wallet==journal and wallet[1]==collateral+reserve
            assert db.execute("SELECT COUNT(*) FROM fills WHERE venue='perp' AND symbol='SOL'").fetchone()==(192,)
        case.tearDown()
        print(json.dumps(dict(clients=32,http_opening_fills=1024,funded_lots=count,ledger_transfers=count*2,private_reads=192,concurrent_fills=192,
            visible_ms=round(visible,2),audit_ms=audit_ms,private=stats(sum(lat[:16],[])),orders=stats(sum(lat[16:],[])),ledger_difference=0)))
    finally:
        case.doClassCleanups()
if __name__=='__main__':main()
