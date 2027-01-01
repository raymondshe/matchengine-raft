"""Run real C2C orders, expiry, account restrictions and perpetual fills on a disposable ledger."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from urllib.parse import urlencode

from c2c_load_users import enroll
from decimal import Decimal
from load_market import stats
from test_platform import PlatformCase


class C2cLoad(PlatformCase):
    sandbox=True


def main(count=4096):
    c=C2cLoad();c.setUpClass()
    clients=32
    next_batch=max(clients,count//4)
    try:
        maker,mid,_=c.user('book-and-merchant')
        tokens=[t for t,_,_ in enroll(c,count//2,"active-client")]
        for i,t in enumerate(tokens):
            c.f.cmd(t,'sandbox_fund')
            if i<clients:c.move(t,'futures',25)
        c.f.cmd(maker,'sandbox_fund');c.move(maker,'futures',500)
        c.f.cmd(maker,'merchant_apply')
        c.f.cmd(c.admin,'merchant_review',target=mid,required='50',decision='approved',reason='并发结算核验')
        c.f.cmd(maker,'merchant_pledge',quantity='50')
        offers=[c.f.cmd(maker,'ad',side=side,price='7',quantity='100',minimum='0.01',maximum='1',methods=['alipay','wechat','bank'])['id'] for side in ['sell','buy']]
        def place(i):
            t=tokens[i%len(tokens)]
            return c.f.cmd(t,'p2p_order',ad=offers[i%2],quantity='0.01',channel=['alipay','wechat','bank'][i%3])['id']
        started=time.monotonic()
        with ThreadPoolExecutor(24) as pool:ids=list(pool.map(place,range(count)))
        posting=time.monotonic()-started
        protected=ids[-clients:]
        for i,oid in enumerate(protected):
            c.f.cmd(tokens[(count-clients+i)%len(tokens)] if i%2==0 else maker,'sandbox_pay',id=oid)
        c.order(maker,'sell','1.152','2000',sym='ETH',venue='perp',leverage=5)
        with closing(sqlite3.connect(c.f.db)) as db:
            with db:
                db.execute("UPDATE p2p_orders SET deadline=0 WHERE state='pending'")
            start=time.monotonic();gate=Barrier(clients+1)
            def work(i):
                t=tokens[i];samples=[]
                gate.wait(timeout=20)
                for _ in range(12):
                    at=time.monotonic()
                    if i%2==0:
                        r=c.order(t,'buy','0.006','2000',sym='ETH',venue='perp',leverage=10)
                        assert r['state']=='filled'
                    else:
                        r=c.f.api('/c2c/orders?state=closed&limit=10',t)
                        assert all(o['state']=='expired' for o in r['items'])
                    samples.append((time.monotonic()-at)*1000)
                return samples
            with ThreadPoolExecutor(clients) as pool:
                tasks=[pool.submit(work,i) for i in range(clients)]
                gate.wait()
                c.wait_for(lambda:db.execute("SELECT count(*) FROM p2p_orders WHERE state='expired'").fetchone()[0]==count-clients,40)
                elapsed=time.monotonic()-start
                latency=[future.result() for future in tasks]
            assert db.execute("SELECT count(*) FROM p2p_orders WHERE state='paid'").fetchone()[0]==clients
            assert db.execute("SELECT count(*) FROM fills WHERE venue='perp'").fetchone()[0]==192
            assert db.execute('SELECT remaining FROM ads WHERE id IN (?,?)',offers).fetchall()==[(9_984_000_000,)]*2
            assert db.execute('SELECT count(*) FROM sandbox_receipts').fetchone()[0]==clients
            active=c.f.api('/c2c/reconciliation',c.admin)['summary']
            assert active['openOrders']==clients and active['mismatches']==0
            assert active['orderEscrow']=='0.32' and active['adStock']=='99.84'
            assert active['expectedHold']==active['fundingHeld']=='100.16'
            with ThreadPoolExecutor(24) as pool:list(pool.map(place,range(next_batch)))
            at=time.monotonic()
            c.f.cmd(c.admin,'user_control',target=mid,field='banned',value=True,reason='批量托管安全复核')
            restriction_ms=(time.monotonic()-at)*1000
            assert db.execute("SELECT count(*) FROM c2c_reviews WHERE restricted_at IS NOT NULL AND state='open'").fetchone()[0]==next_batch+clients
            assert db.execute('SELECT count(*) FROM c2c_review_rooms').fetchone()[0]==0
            assert db.execute("SELECT count(*) FROM p2p_orders WHERE state='disputed'").fetchone()[0]==next_batch+clients
            assert db.execute("SELECT sum(held) FROM wallets WHERE wallet='funding' AND asset='USDT'").fetchone()[0]==(next_batch+clients)*10**6
            assert db.execute("SELECT held FROM wallets WHERE wallet='merchant_bond' AND uid=?",(mid,)).fetchone()[0]==50*10**8
            blocked=c.f.api('/c2c/reconciliation',c.admin)['summary']
            assert blocked['mismatches']==0 and blocked['openOrders']==next_batch+clients
            assert blocked['expectedHold']==blocked['fundingHeld']==blocked['orderEscrow'] and Decimal(blocked['orderEscrow'])==Decimal(next_batch+clients)/100
            assert blocked['bond']==blocked['bondJournal']=='50' and blocked['reserved']=='0'
            before=None;seen=set()
            while True:
                q={'phase':'escrow','state':'open','limit':70}
                if before:q['before']=before
                page=c.f.api('/c2c/reviews?'+urlencode(q),c.support)
                for record in page['items']:
                    assert record['seq'] not in seen;seen.add(record['seq'])
                before=page['next']
                if not before:break
            assert len(seen)==next_batch+clients
            assert db.execute('PRAGMA foreign_key_check').fetchall()==[]
        c.tearDown()
        print(json.dumps({'accounts':len(tokens)+1,'created_orders':count+next_batch,'initial_order_seconds':round(posting,3),'expired':count-clients,
            'drain_seconds':round(elapsed,3),'protected_paid':clients,'held_for_review':len(seen),'restriction_ms':round(restriction_ms,2),'simultaneous_clients':clients,
            'perpetual_fills':192,'perpetual_ms':stats([n for i in range(0,clients,2) for n in latency[i]]),
            'private_history_ms':stats([n for i in range(1,clients,2) for n in latency[i]])}))
    finally:c.doClassCleanups()


if __name__=="__main__":
    from argparse import ArgumentParser
    parser=ArgumentParser(description=__doc__)
    parser.add_argument("--orders",type=int,choices=(64,128,256,512,1024,2048,4096),default=4096)
    main(parser.parse_args().orders)
