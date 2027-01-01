"""Price and settle a shared real trigger across accounts, ranks and two concurrent HTTP writers."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import json
import sqlite3
import time
import uuid

from fixture import Instance
from load_market import stats
from test_c2c_incoming import second_service
from test_condition_pegs import leg
from test_ledger_recovery import command
from test_order_limits import counts,rules
from test_platform import PlatformCase


def run(clients,total):
    case=PlatformCase()
    size=Decimal('.004')
    ranks=(2,5,10,20,50,101)
    accounts=12
    with Instance() as f,second_service(f) as peer:
        case.f=f
        admin=f.api('/login',data=f.staff['平台管理员'])['token']
        rules(f,admin,counts(200,max(5,total//accounts),20))
        maker,_,_=case.user('conditional-depth-maker')
        driver,_,_=case.user('conditional-print')
        capital=Decimal(total)*size*2000+2000
        case.credit(maker,capital)
        case.move(maker,'spot',capital)
        case.credit(driver,1,native=True)
        case.move(driver,'spot',1,'ETH')
        case.order(maker,'buy','.003',2000)
        case.order(driver,'sell','.003',2000)
        sellers=[]
        for i in range(accounts):
            actor,_,_=case.user('conditional-seller-'+str(i))
            case.credit(actor,1,native=True)
            case.move(actor,'spot',1,'ETH')
            sellers.append(actor)
        case.order(maker,'buy','.003',1990)
        for i in range(101):
            qty=size*total/2 if i<2 else size
            case.order(maker,'buy',qty,1980-i)
        def place(job):
            server,other=(peer,f) if job%2 else (f,peer)
            rank=ranks[job%len(ranks)]
            body=dict(symbol='ETH',wallet='spot',side='sell',quantity=str(size),stopLoss=leg(1990,offset=rank-1,timeInForce='IOC'))
            customer=sellers[job%accounts]
            nonce=uuid.uuid4().hex
            started=time.perf_counter()
            ack=server.cmd(customer,'spot_peg_condition',nonce=nonce,**body)
            elapsed=(time.perf_counter()-started)*1000
            assert ack['state']=='armed' and ack['reserved']=='0.004'
            if job%2==0:assert other.cmd(customer,'spot_peg_condition',nonce=nonce,**body)==ack
            return ack['id'],rank,customer,elapsed
        before=time.perf_counter()
        with ThreadPoolExecutor(clients) as pool:
            jobs=list(pool.map(place,range(total)))
        placements=time.perf_counter()-before
        assert len({j[0] for j in jobs})==total
        for actor in sellers:
            assert case.wallet(actor,'spot','ETH',field='held')==size*total/accounts
        before=time.perf_counter()
        trigger=case.order(driver,'sell','.003',1990)
        trigger_ms=(time.perf_counter()-before)*1000
        seq=f.api('/orders/receipt?order='+trigger['id'],driver)['items'][0]['seq']
        def inspect(job):
            plan,rank,owner,_=job
            row=peer.api('/spot/conditions?id='+plan,owner)['items'][0]
            assert row['state']=='filled' and row['observedSeq']==seq and row['reserved']=='0'
            sample=row['executionPricing']
            quote=sample['quote']
            assert sample['fill']==seq and quote['levels']==[str(1980-i) for i in range(rank)]
            child=row['order']
            assert child['price']==str(1981-rank) and child['filled']=='0.004'
            return child['id'],quote['bookRevision']
        with ThreadPoolExecutor(clients) as pool:
            receipts=list(pool.map(inspect,jobs))
        assert len({v[0] for v in receipts})==total and len({v[1] for v in receipts})==1
        with closing(sqlite3.connect(f.db)) as db:
            executions=db.execute("SELECT f.price,count(*) FROM fills f JOIN spot_plans p ON p.child_id=f.sell GROUP BY f.price ORDER BY f.price").fetchall()
            assert executions==[(1979*10**8,total//2),(1980*10**8,total//2)]
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
        assert sum(case.wallet(actor,'spot') for actor in sellers)==size*(1980+1979)*total/2
        assert all(case.wallet(actor,'spot','ETH')==1-size*total/accounts and case.wallet(actor,'spot','ETH',field='held')==0 for actor in sellers)
        audit=command(f,'audit-condition-pegs')
        assert audit==dict(available=True,legs=total,samples=total,orders=total,listActivations=0,mismatches=0)
        for check in ('audit-wallets','audit-spot-pegs','audit-spot-settlements','audit-trade-fees','audit-order-limits'):
            assert command(f,check)['mismatches']==0
        print(json.dumps(dict(clients=clients,accounts=accounts,processes=2,registered=total,duplicates=total//2,fills=total,
                              selectedRanks=ranks,distinctRevisions=1,triggerAndSettleMs=round(trigger_ms,2),
                              registrationsPerSecond=round(total/placements,2),registration=stats([j[3] for j in jobs]),mismatches=0)))


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--clients',type=int,choices=(32,64,128),default=64)
    parser.add_argument('--orders',type=int,choices=(96,192,384),default=192)
    args=parser.parse_args()
    run(args.clients,args.orders)
