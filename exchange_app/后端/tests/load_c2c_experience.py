"""Two Rust writers and 24 buyers moving through three different completed-order bands on a funded ledger."""
import json
import sqlite3
import time
import uuid
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from threading import Barrier

from load_market import stats
from run_c2c_blocks import merchant
from run_insurance_settlements import FundedExchange
from test_c2c_ads import AdHelpers
from test_c2c_experience import FIRST, RAILS, advertise, market, settle
from test_c2c_incoming import second_service
from test_c2c_offers import authorize, booking

LIMITS = (FIRST, {'min':1,'max':1}, {'min':2,'max':None})


def main():
    with ExitStack() as stack:
        e=FundedExchange(stack,capacity=40);f=e.f
        case=AdHelpers();case.f=f;case.admin=e.admin
        shops=[]
        for i in range(6):
            seller,uid,initial,addr,_=merchant(e,case,'成交单数商家'+str(i),'7')
            first=case.edit(seller,case.terms(seller,initial),quantity='12',maximum='6',orderLimits=FIRST)['id']
            ads=[first]+[advertise(f,seller,l,quantity='12',maximum='6')['id'] for l in LIMITS[1:]]
            shops.append((seller,uid,addr,ads))
        buyers=[case.user('周期买家'+str(i)) for i in range(24)]
        peer=stack.enter_context(second_service(f))
        gate=Barrier(len(buyers)+8)
        def buy(i):
            t,_,_=buyers[i];seller,uid,_,ads=shops[i%len(shops)];elapsed=[]
            gate.wait()
            for j,rail in enumerate(RAILS):
                source,dest=(f,peer) if (i+j)%2 else (peer,f)
                start=time.perf_counter()
                offers=market(source,t,tradable=1,owner=uid,channel=rail)
                assert offers['completedOrders']==str(j) and [a['id'] for a in offers['items']]==[ads[j]]
                q=authorize(source,t,ads[j],channel=rail,amount='1')
                assert q['orderLimits']==LIMITS[j]
                command=booking(q);nonce=uuid.uuid4().hex
                ack=dest.api('/command',t,command,nonce)
                assert source.api('/command',t,command,nonce)==ack
                elapsed.append((time.perf_counter()-start)*1000)
                settle(f,t,seller,ack['id'])
                receipt=case.read(t,ack['id'])
                assert receipt['experienceAtOrder']==dict(eligible=True,completed=str(j),limits=LIMITS[j])
            assert case.wallet(t)==3
            return elapsed
        def read(worker):
            gate.wait();latencies=[]
            for j in range(64):
                service=(peer if j%2 else f);user,uid,_=buyers[(j+worker)%len(buyers)]
                start=time.perf_counter()
                page=market(service,user,tradable=1,channel=RAILS[j%3])
                n=int(page['completedOrders'])
                assert page['viewer']==uid and len(page['items'])==len(shops)
                assert all(row['orderLimits']==LIMITS[min(n,2)] and row['experienceEligible'] for row in page['items'])
                latencies.append((time.perf_counter()-start)*1000)
            return latencies
        with ThreadPoolExecutor(32) as pool:
            orders=[pool.submit(buy,i) for i in range(24)];views=[pool.submit(read,i) for i in range(8)]
            bookings=[t for r in orders for t in r.result()]
            browsing=[t for r in views for t in r.result()]
        for seller,uid,addr,ads in shops:
            assert case.wallet(seller,'merchant_bond',field='held')==100 and e.node.token_balance(addr)==155*10**6
            assert market(f,seller,personal=1)['completedOrders']=='12'
        with closing(sqlite3.connect(f.db)) as db:
            assert Counter(x[0] for x in db.execute('SELECT state FROM p2p_orders'))=={'filled':72}
            assert dict(db.execute('SELECT completed,count(*) FROM c2c_order_eligibility GROUP BY completed'))=={0:24,1:24,2:24}
            plan=str(db.execute('EXPLAIN QUERY PLAN SELECT completed FROM c2c_experience_now WHERE uid=?',('x',)).fetchall())
            assert 'SCAN c2c_experience' not in plan and 'PRIMARY KEY' in plan,plan
        s=case.audit()['summary'];assert (s['experienceAds'],s['experienceOrders'],s['mismatches'])==(18,72,0)
        case.tearDown()
        print(json.dumps(dict(servers=2,buyers=24,fundedMerchants=6,eligibilityBands=3,rails=3,settled=len(bookings),duplicateReceipts=len(bookings),
                              hallReads=len(browsing),hallMs=stats(browsing),hallQuoteConfirmReplayMs=stats(bookings),mismatches=0)))

if __name__=='__main__':main()
