"""Run two schedulers on one disposable ledger and compare every participant wallet."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
import json
import sqlite3
import time
import uuid
from test_c2c_incoming import second_service
from test_grid import Grid, ROOT, accept, spec

def run():
    x=Grid()
    try:
        x.setUp()
        f=x.f
        users=[]
        for k in range(16):
            t,uid,_=x.user('liquidity'+str(k))
            f.cmd(t,'sandbox_fund')
            f.cmd(t,'sandbox_trade_assets')
            x.move(t,'spot',300)
            x.move(t,'spot','.1','ETH')
            users.append(t)
        x.move(x.b,'spot','.2','ETH')
        x.move(x.b,'spot',200)
        with second_service(f) as peer:
            work=[]
            for tok in users:
                q=f.api(ROOT+'/preview',tok,spec(grids=6,lower='1700',upper='2300'))
                nonce=uuid.uuid4().hex
                for s in (f,peer):work.append((s,tok,accept(q),nonce))
            def post(params):
                s,t,b,key=params
                for j in range(6):
                    r=s.api('/command',t,b,key,want=(200,429,503))
                    if r.get('id'):return r
                    time.sleep((j+1)*.06)
                raise AssertionError('grid did not finish')
            def count(n):
                with closing(sqlite3.connect(f.db)) as db:
                    return db.execute('SELECT COUNT(*) FROM spot_grid_legs').fetchone()==(n,)
            with ThreadPoolExecutor(16) as pool:
                replies=list(pool.map(post,work))
                assert len(set(r['id'] for r in replies))==16
                assert all(a==b for a,b in zip(replies[::2],replies[1::2]))
                assert count(96)
                # One sell fills 16 ordinary resting bids. All 16 opposite orders
                # must be visible before we send the actual buyer.
                start=time.monotonic()
                x.order(x.b,'sell','.16',1900)
                x.wait_for(lambda:count(112))
                first=time.monotonic()
                x.order(x.b,'buy','.16',2000)
                x.wait_for(lambda:count(128))
                last=time.monotonic()
                cancels=[]
                for t,r in zip(users,replies[::2]):
                    plan=peer.api(ROOT+'/events?id='+r['id'],t)['plan']
                    assert plan['completed']==1 and plan['totals']['net']['quote']=='1'
                    assert plan['heldBase']=='0.03' and plan['heldQuote']=='54'
                    for srv in (f,peer):cancels.append((srv,t,dict(kind='grid_stop',id=r['id']),r['id']))
                stopped=list(pool.map(post,cancels))
                assert all(r['count']==6 for r in stopped)
                assert all(a==b for a,b in zip(stopped[::2],stopped[1::2]))
        for t in users:
            assert x.wallet(t,'spot')==301 and x.wallet(t,'spot','ETH')==D('.1')
            assert x.wallet(t,'spot',field='held')==x.wallet(t,'spot','ETH','held')==0
        assert x.wallet(x.b,'spot')==484 and x.wallet(x.b,'spot','ETH')==D('.3')
        x.audit(16,128)
        print(json.dumps(dict(accounts=16,plans=16,duplicateCommands=32,orders=128,matchedRounds=16,
            allSellsReadyMs=round((first-start)*1000),allBidsRestoredMs=round((last-first)*1000),mismatches=0)))
    finally:x.doCleanups()

if __name__=='__main__':run()
