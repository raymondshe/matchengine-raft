"""Two scheduler processes on one isolated exchange, nonce replays and real downtime."""
from contextlib import closing
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal as D
import json
import sqlite3
import time
import uuid
import random
from test_c2c_incoming import second_service
from test_twap import Timed,ROOT,accept,instruction


def measure():
    case=Timed()
    try:
        case.setUp()
        f=case.f
        # Complete a whole missed window with the service actually stopped.
        case.order(case.b,'sell','0.04',2000)
        i=case.submit(parts=3,quantity='0.03')['id']
        leg=case.step(i,1)
        f.stop()
        time.sleep(max(0,leg['plan']['nextMs']/1000+10.5-time.time()))
        f.start()
        rec=case.step(i,3)
        p=rec['plan']
        assert (p['state'],p['filled'],p['missed'],p['attempts'])==('partial','0.02','0.01',2),p
        assert [e['action'] for e in rec['items']]==['slice','missed','slice']
        assert rec['items'][0]['quantity']=='0.01'
        assert case.wallet(case.a,'spot')==260 and case.wallet(case.a,'spot','ETH')==D('.02')
        print('Service offline for middle interval. Skipped 0.01 ETH. Last fill stayed at 0.01 ETH.',flush=True)
        # 16 buyers and four plans per buyer use exactly 1.28 ETH.
        people=[]
        for k in range(16):
            who,uid,_=case.user('timed'+str(k))
            f.cmd(who,'sandbox_fund')
            case.move(who,'spot',200)
            people.append(who)
        for k in range(3):
            maker,_,_=case.user('liquid'+str(k))
            f.cmd(maker,'sandbox_trade_assets')
            case.move(maker,'spot','0.5','ETH')
            case.order(maker,'sell','0.5',2000)
        with second_service(f) as peer:
            work=[]
            for user in people:
                for j in range(4):
                    q=f.api(ROOT+'/preview',user,instruction())
                    nonce=uuid.uuid4().hex
                    for service in [f,peer]:work.append((service,user,q,nonce))
            random.Random(54).shuffle(work)
            def submit(args):
                s,t,q,key=args
                for k in range(6):
                    r=s.api('/command',t,accept(q),key,want=(200,429,503))
                    if r.get('id'):
                        assert r['id']==q['terms']['id']
                        return r
                    time.sleep((k+1)*.05)
                raise AssertionError('TWAP submission did not finish')
            with ThreadPoolExecutor(16) as pool:
                receipts=list(pool.map(submit,work))
            assert len({r['id'] for r in receipts})==64
            def finished():
                with closing(sqlite3.connect(f.db)) as db:
                    return db.execute("SELECT COUNT(*) FROM twap_plans WHERE state='filled'").fetchone()==(64,)
            case.wait_for(finished,35)
            for tok in people:
                assert case.wallet(tok,'spot','ETH')==D('.08') and case.wallet(tok,'spot')==40
                assert case.wallet(tok,'spot',field='held')==0
                rows=peer.api(ROOT+'?active=false',tok)['items']
                assert len(rows)==4 and all(p['filled']=='0.02' and p['amount']=='40' for p in rows)
        with closing(sqlite3.connect(f.db)) as db:
            lag=[x['atMs']-x['dueMs'] for x in (json.loads(r[0]) for r in db.execute("SELECT data FROM twap_events WHERE child IS NOT NULL AND plan<>?",(i,)))]
            assert len(lag)==128 and min(lag)>=0 and max(lag)<10000
            assert db.execute('SELECT COUNT(DISTINCT child) FROM twap_events').fetchone()==(130,)
        case.audit(65,130)
        case.tearDown()
        print(json.dumps(dict(accounts=16,plans=64,retries=64,children=len(lag),p95LagMs=sorted(lag)[121],maxLagMs=max(lag),mismatches=0)))
    finally:
        case.doCleanups()

if __name__=='__main__':measure()
