"""Personalized hall and checkout on two Rust processes sharing a funded C2C order book."""
import json
import time
import uuid
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack,closing
from decimal import Decimal
from threading import Barrier
import sqlite3

from load_market import stats
from run_insurance_settlements import FundedExchange
from run_c2c_blocks import merchant, change, RAILS
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service


def main():
    shops,customers=8,24
    with ExitStack() as stack:
        exchange=FundedExchange(stack,capacity=shops+customers+5)
        f=exchange.f;case=AdHelpers();case.f=f;case.admin=exchange.admin
        sellers=[merchant(exchange,case,'交易方-'+str(i),str(Decimal('7')+Decimal(i)/100)) for i in range(shops)]
        buyers=[case.user('名单测试-'+str(i)) for i in range(customers)]
        peer=stack.enter_context(second_service(f))
        old=[case.preview(token,'1') for token,_,_ in buyers]
        def book(i):
            token,uid,_=buyers[i]
            for j,(s,sid,_,_,_) in enumerate(sellers):
                if j==i%shops:continue
                if (i+j)%2:change(f,s,uid)
                else:change(peer,token,sid)
        with ThreadPoolExecutor(12) as workers:list(workers.map(book,range(customers)))
        stale=0
        for i,(token,_,_) in enumerate(buyers):
            if i%shops:
                case.place(token,old[i],want=409);stale+=1

        def market(i, service):
            buyer,uid,_=buyers[i]
            rows=service.api('/c2c/market?personal=1&side=buy&channel=bank',buyer)
            assert rows['viewer']==uid
            accepted=[r['owner'] for r in rows['items'] if 'tradeRestriction' not in r]
            assert accepted==[sellers[i%shops][1]]
            assert all(r.get('tradeRestriction')==('unavailable' if (i+j)%2 else 'mine')
                       for j,r in enumerate(rows['items']) if j!=i%shops)
            return rows

        race=Barrier(customers+8)
        def checkout(i):
            buyer,_,_=buyers[i];seller,sid,_,_,_=sellers[i%shops]
            race.wait();latencies=[]
            for j,rail in enumerate(RAILS):
                first,second=(f,peer) if (i+j)%2 else (peer,f)
                started=time.perf_counter()
                q=first.api('/c2c/express/quote',buyer,dict(side='buy',unit='USDT',amount='1',channel=rail))['quote']
                assert q['merchant']==sid
                body=dict(kind='p2p_order',expressQuote=q['proof'],ad=q['ad'],channel=rail,quantity=q['quantity'],expectedPrice=q['price'])
                nonce=uuid.uuid4().hex
                saved=second.api('/command',buyer,body,nonce)
                assert first.api('/command',buyer,body,nonce)==saved
                latencies.append((time.perf_counter()-started)*1000)
                first.cmd(buyer,'p2p_step',id=saved['id'],step='paid',payerReference='LOCAL-'+str(i)+'-'+rail)
                f.release(seller,saved['id'])
            assert case.wallet(buyer)==3
            return latencies

        def read(worker):
            times=[];race.wait()
            for j in range(64):
                i=(j+worker)%customers;source=(peer if j%2 else f);now=time.perf_counter()
                market(i,source)
                times.append((time.perf_counter()-now)*1000)
            return times
        with ThreadPoolExecutor(customers+8) as pool:
            orders=[pool.submit(checkout,i) for i in range(customers)]
            views=[pool.submit(read,i) for i in range(8)]
            booking=[t for job in orders for t in job.result()]
            browsing=[t for job in views for t in job.result()]
        expected=customers*len(RAILS)
        for seller,_,_,addr,_ in sellers:
            assert case.wallet(seller,'merchant_bond',field='held')==100 and exchange.node.token_balance(addr)==155*10**6
        with closing(sqlite3.connect(f.db)) as db:
            assert dict(db.execute('SELECT state,count(*) FROM p2p_orders GROUP BY state'))=={'filled':expected}
            assert Counter(row[0] for row in db.execute('SELECT seller FROM p2p_orders'))==Counter({s[1]:expected//shops for s in sellers})
            plan=str(db.execute('EXPLAIN QUERY PLAN SELECT 1 FROM c2c_unavailable_pairs WHERE viewer=? AND counterparty=?',('x','y')).fetchall())
            assert 'SCAN c2c_block_heads' not in plan and plan.count('PRIMARY KEY')>=2,plan
        audit=case.audit()['summary']
        assert (audit['blockedRelationships'],audit['checkedCounterpartyOrders'],audit['mismatches'])==(customers*(shops-1),expected,0)
        case.tearDown()
        print(json.dumps({'servers':2,'buyers':customers,'fundedMerchants':shops,'protectedPairs':customers*(shops-1),
          'priorQuotesRefused':stale,'settledOrders':expected,'duplicateConfirmations':expected,'rails':3,'hallReads':len(browsing),
          'hallMs':stats(browsing),'quoteConfirmReplayMs':stats(booking),'mismatches':0}))

if __name__=='__main__':main()
