"""Concurrent funded borrowers and readers on two Rust processes sharing one finite USDT pool."""
import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack,closing
from threading import Barrier

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service

MARKETS=('ETH','BTC','BNB','SOL')


def main(clients=32, rounds=4):
    with ExitStack() as stack:
        e=FundedExchange(stack,capacity=clients+2)
        c,f=e.case,e.f
        e.deposit(e.admin,clients*50)
        f.cmd(e.admin,'fund_pool',asset='USDT',quantity=str(clients*50))
        users=[]
        for i in range(clients):
            token,uid,_=c.user('margin-load'+str(i))
            e.deposit(token,100)
            for symbol in MARKETS: c.move(token,'margin:'+symbol,25)
            users.append((token,uid))
        peers=(f,stack.enter_context(second_service(f)))
        start=Barrier(2*clients)
        def writer(i):
            token,_=users[i];timings=[];replayed=0
            start.wait()
            for r in range(rounds):
                for j in range(4):
                    sym=MARKETS[(j+i+r)%4]
                    service=peers[(i+j)%2]
                    t=time.monotonic()
                    nonce=uuid.uuid4().hex
                    arg=dict(symbol=sym,asset='USDT',quantity='10',nonce=nonce)
                    first=service.cmd(token,'borrow',**arg)
                    assert first['wallet']=='margin:'+sym
                    timings.append((time.monotonic()-t)*1000)
                    if j==0:
                        assert peers[1-(i+j)%2].cmd(token,'borrow',**arg)==first
                        replayed+=1
                for j in range(4):
                    t=time.monotonic()
                    sym=MARKETS[(j+i+r+2)%4]
                    assert peers[(i+j+1)%2].cmd(token,'repay',symbol=sym,asset='USDT',repayAll=True)['wallet']=='margin:'+sym
                    timings.append((time.monotonic()-t)*1000)
            return timings,replayed
        def reader(i):
            token,_=users[i];timings=[]
            start.wait()
            for j in range(rounds*8):
                t=time.monotonic()
                sym=MARKETS[(i+j)%4]
                history=peers[(i+j)%2].api('/margin/history?symbol='+sym+'&limit=3',token)
                assert history['symbol']==sym and all(r['symbol']==sym for r in history['items'])
                timings.append((time.monotonic()-t)*1000)
            return timings
        with ThreadPoolExecutor(2*clients) as pool:
            writes=[pool.submit(writer,i) for i in range(clients)]
            reads=[pool.submit(reader,i) for i in range(clients)]
            outcomes=[job.result() for job in writes];readings=[job.result() for job in reads]
        audit=f.api('/margin/reconciliation',e.admin)
        assert audit['mismatches']==0 and audit['events']==clients*rounds*8 and all(row['accounts']==0 for row in audit['markets'])
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT count(*) FROM margin_loan_events WHERE open_principal<>0').fetchone()==(0,)
            assert db.execute("SELECT min(free_after) FROM movements WHERE wallet='lending' AND asset='USDT'").fetchone()[0]>=0
            for _,uid in users:
                assert db.execute('SELECT count(*) FROM loans WHERE uid=? AND principal=0 AND interest=0',(uid,)).fetchone()==(4,)
        f.cli('audit-wallets');c.tearDown()
        print(json.dumps(dict(processes=2,customers=clients,concurrentClients=clients*2,borrowRepayCommands=audit['events'],
            nonceReplays=sum(r for _,r in outcomes),privateReads=sum(map(len,readings)),mismatches=audit['mismatches'],
            writeLatencyMs=stats([t for samples,_ in outcomes for t in samples]),readLatencyMs=stats([t for row in readings for t in row]))))

if __name__=='__main__':main()
