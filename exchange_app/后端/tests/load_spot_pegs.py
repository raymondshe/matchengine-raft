"""Exercise occupied-level lookup and exact settlement under concurrent readers and writers."""
import argparse
import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier

from fixture import Instance
from load_market import stats
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_platform import PlatformCase
from test_spot_pegs import terms, ticket


def main(clients,rounds):
    writers,readers=clients*3//4,clients//4
    size=Decimal('.003')
    best=1990
    expected=writers*rounds
    workers=writers+readers
    buyer_count=12
    capital=max(Decimal(350),size*best*(expected//buyer_count)+20)
    resting=max(Decimal(2),size*(expected+1))
    c=PlatformCase()
    with Instance() as f, second_service(f) as peer:
        c.f=f
        maker,_,_=c.user('spot-level-maker')
        c.credit(maker,resting+1,native=True)
        c.move(maker,'spot',resting+1,'ETH')
        c.order(maker,'sell',resting,best)
        for i in range(1,20):c.order(maker,'sell',size,best+i)
        buyers=[]
        for i in range(buyer_count):
            token,_,_=c.user('level-'+str(i))
            c.credit(token,capital)
            c.move(token,'spot',capital)
            buyers.append(token)
        gate=Barrier(workers+1)
        def run(worker):
            write_times=[];read_times=[];replays=[]
            service,other=(peer,f) if worker%2 else (f,peer)
            gate.wait(15)
            for cycle in range(rounds):
                rank=(1,2,5,20)[(worker+cycle)%4]
                started=time.perf_counter()
                if worker>=writers:
                    quote=service.api('/market/spot-peg?symbol=ETH&side=buy&pegPriceType=MARKET_PEG&pegOffsetType=PRICE_LEVEL&pegOffsetValue='+str(rank-1))
                    assert quote['levels']==[str(best+n) for n in range(rank)]
                    read_times.append((time.perf_counter()-started)*1000)
                    continue
                nonce=uuid.uuid4().hex
                body=ticket(qty=str(size),timeInForce='IOC',**terms(offset=rank-1))
                customer=buyers[worker%len(buyers)]
                receipt=service.cmd(customer,'spot_peg_order',nonce=nonce,**body)
                write_times.append((time.perf_counter()-started)*1000)
                assert receipt['filled']=='0.003' and receipt['state']=='filled'
                assert receipt['spotPeg']['peggedPrice']==str(best+rank-1)
                if cycle%4==0:
                    start=time.perf_counter()
                    assert other.cmd(customer,'spot_peg_order',nonce=nonce,**body)==receipt
                    replays.append((time.perf_counter()-start)*1000)
            return write_times,read_times,replays
        with ThreadPoolExecutor(workers) as pool:
            futures=[pool.submit(run,i) for i in range(workers)]
            started=time.perf_counter();gate.wait(15)
            samples=[fut.result() for fut in futures]
            elapsed=time.perf_counter()-started
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT count(*),count(DISTINCT buy),min(price),max(price) FROM fills WHERE venue='spot' AND taker_side='buy'").fetchone()==(expected,expected,best*10**8,best*10**8)
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
        assert command(f,'audit-spot-pegs')==dict(available=True,orders=expected,mismatches=0)
        for check in ('audit-wallets','audit-trade-fees','audit-spot-settlements','audit-order-limits'):
            assert command(f,check)['mismatches']==0
        for who in buyers:
            assert c.wallet(who,'spot')==capital-best*size*(expected//len(buyers))
            assert c.wallet(who,'spot','ETH')==size*(expected//len(buyers))
        merged=[[ms for run_ in samples for ms in run_[index]] for index in range(3)]
        print(json.dumps(dict(clients=workers,writers=writers,processes=2,fills=expected,reads=len(merged[1]),
                              duplicates=len(merged[2]),completedPerSecond=round(expected/elapsed,2),
                              orders=stats(merged[0]),quotes=stats(merged[1]),replays=stats(merged[2]),mismatches=0)))


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--clients',type=int,choices=(32,64,128),default=32)
    parser.add_argument('--rounds',type=int,default=24)
    args=parser.parse_args()
    if not 1<=args.rounds<=100:parser.error('rounds must be between 1 and 100')
    main(args.clients,args.rounds)
