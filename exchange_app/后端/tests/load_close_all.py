"""Close a funded 20,000-lot portfolio alongside other accounts' perpetual trades."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from test_platform import PlatformCase
from test_order_limits import counts, rules, snapshot
from load_market import stats

LOTS, CLOSE_COUNT, CLIENTS = 20000, 123, 24


def main():
    case=PlatformCase();case.setUpClass()
    try:
        f=case.f
        def account(name,cash):
            token,uid,_=case.user(name)
            case.credit(token,cash);case.move(token,'futures',cash)
            return token,uid
        a,owner=account('bulk-owner',65000)
        b,_=account('bulk-pair',65000)
        maker,_=account('bulk-maker',8000)
        others=[account('active-'+str(i),1000)[0] for i in range(CLIENTS)]
        def order(token,symbol,side,quantity,price,**opts):
            return case.order(token,side,quantity,price,sym=symbol,venue='perp',leverage=2,**opts)
        order(a,'BTC','buy','2',60000);order(b,'BTC','sell','2',60000)
        original=f.api('/positions/risk?symbol=BTCUSDT',a)['selected']['id']
        ids=[original]+['batch-position-'+str(i) for i in range(1,LOTS)]
        f.stop()
        with closing(sqlite3.connect(f.db)) as db,db:
            fields='SUM(quantity),SUM(long_margin),SUM(short_margin)'
            original_totals=db.execute('SELECT '+fields+' FROM contracts').fetchone()
            amounts=tuple(v//LOTS for v in original_totals)
            db.execute('UPDATE contracts SET quantity=?,long_margin=?,short_margin=? WHERE id=?',(*amounts,original))
            db.executemany("INSERT INTO contracts(id,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,created) SELECT ?,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,created FROM contracts WHERE id=?",((k,original) for k in ids[1:]))
            assert original_totals==db.execute('SELECT '+fields+' FROM contracts').fetchone()
        f.start()
        original_limits = f.api('/market?venue=perp&symbol=BTC')['rules']['openOrderLimits']['maximum']
        # The isolated portfolio needs room for 512 resting orders and 1,024 conditional exits.
        rules(f, case.admin, counts(1536, 1024), scope='futures', symbol='BTC')
        def reserve(i):
            if i<256:return order(a,'BTC','sell','.0001',65000,intent='close',contract=ids[i])
            if i<512:return order(a,'BTC','buy','.0001',56000)
            return f.cmd(a,'position_exit',contract=ids[i],symbol='BTC',sizeMode='all',workingType='contract',
                         strategy='trailing',callbackRate='2',activationPrice='65000')
        with ThreadPoolExecutor(20) as pool:list(pool.map(reserve,range(1536)))
        assert snapshot(f, a, 'futures', 'BTC')['used'] == counts(1536, 1024)
        rules(f, case.admin, original_limits, scope='futures', symbol='BTC')
        order(maker,'BTC','buy',str(CLOSE_COUNT/10000),59900)
        order(maker,'ETH','sell','2.88',2000)
        q=f.api('/positions/close-all/quote',a)
        assert q['orders']==512 and q['conditions']==1024 and q['positions'][0]['lots']==LOTS
        start=time.perf_counter()
        batch=f.cmd(a,'position_close_all',authorization=q['authorization'])['id']
        accepted=time.perf_counter()-start
        gate=Barrier(CLIENTS+8+1)
        def traffic(i):
            delay=[];gate.wait(timeout=25)
            for _ in range(12):
                at=time.perf_counter()
                if i<CLIENTS:
                    assert order(others[i],'ETH','buy','.01',2000)['state']=='filled'
                else:
                    result=f.api('/positions/close-all/'+batch+'?limit=10',a)
                    assert len(result['items'])==10 and result['totals'][0]['quantity']=='2'
                delay.append((time.perf_counter()-at)*1000)
            return delay
        with ThreadPoolExecutor(CLIENTS+8) as pool:
            futures=[pool.submit(traffic,i) for i in range(CLIENTS+8)]
            gate.wait(timeout=25)
            case.wait_for(lambda:f.api('/positions/close-all/'+batch+'?limit=2',a)['batch']['state']!='running',125)
            elapsed=time.perf_counter()-start
            samples=[task.result() for task in futures]
        path='/positions/close-all/'+batch
        result=f.api(path,a)
        group=result['totals'][0]
        assert result['batch']['state']=='done' and group=={'symbol':'BTC','side':'long','quantity':'2','lots':LOTS,
            'filled':'0.0123','otherClosed':'0','remaining':'1.9877','waiting':0},group
        total=0;previous=2**63;cursor=''
        while True:
            page=f.api(path+'?filter=residual&limit=100'+('&before='+cursor if cursor else ''),a)
            for row in page['items']:
                assert int(row['seq'])<previous and row['state']=='unfilled' and row['remaining']=='0.0001'
                previous=int(row['seq']);total+=1
            cursor=page['next']
            if not cursor:break
        assert total==LOTS-CLOSE_COUNT
        assert f.api(path+'/audit',case.admin)['mismatches']==0
        f.cli('audit-close-all')
        assert snapshot(f, a, 'futures', 'BTC')['used'] == counts(0)
        f.cli('audit-order-limits')
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM orders WHERE uid=? AND kind='market' AND intent='close'",(owner,)).fetchone()[0]==CLOSE_COUNT
            assert db.execute("SELECT COUNT(*) FROM fills WHERE symbol='ETH'").fetchone()[0]==CLIENTS*12
            assert db.execute("SELECT count(*) FROM contracts WHERE buyer=? AND symbol='BTC' AND state='open'",(owner,)).fetchone()[0]==total
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
            assert 'close_carry' in str(db.execute("EXPLAIN QUERY PLAN SELECT seq FROM close_legs WHERE contract='c' AND is_long=1 AND state='waiting'").fetchall())
            assert 'close_pending' in str(db.execute("EXPLAIN QUERY PLAN SELECT seq FROM close_legs WHERE batch=1 AND state='waiting' ORDER BY seq LIMIT 1").fetchall())
            assert 'close_residual' in str(db.execute("EXPLAIN QUERY PLAN SELECT seq FROM close_legs WHERE batch=1 AND seq<9 AND state<>'waiting' AND requested-moved-filled-other_closed>0 ORDER BY seq DESC LIMIT 10").fetchall())
        case.tearDown()
        print(json.dumps(dict(accounts=CLIENTS+3,lots=LOTS,orders_cancelled=q['orders'],conditions_cancelled=q['conditions'],
                              acknowledgement_ms=round(accepted*1000,2),completed_seconds=round(elapsed,3),matched=CLOSE_COUNT,
                              limitsAtClose=original_limits,remaining=total,concurrent_trades=CLIENTS*12,private_reads=8*12,trade_ms=stats(sum(samples[:CLIENTS],[])),
                              report_ms=stats(sum(samples[CLIENTS:],[])),audit_differences=0)))
    finally:case.doClassCleanups()


if __name__=='__main__':
    main()
