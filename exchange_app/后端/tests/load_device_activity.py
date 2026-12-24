"""Concurrent owner denials, private activity reads and real matching from two Rust processes."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from decimal import Decimal
import json
import secrets
from threading import Barrier
import time

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_device_activity import deny,pending
from test_ledger_recovery import command


def main():
    accounts,traders,readers,rounds=16,8,8,64
    with ExitStack() as stack:
        e=FundedExchange(stack,capacity=accounts+traders+3);f=e.f
        people=[]
        for i in range(accounts):
            token,uid,creds=e.case.user("device-volume-"+str(i))
            e.deposit(token,100);e.case.move(token,"spot",100)
            order=e.case.order(token,"buy",".01",1900)
            device=secrets.token_hex(32)
            f.email_proof("device",{**creds,"deviceLabel":"受测申请 "+str(i)},device)
            r,=pending(f,token)["items"]
            people.append((token,uid,r["id"],order["id"]))
        counter,_,_=e.trader("device-matching-maker")
        e.order(counter,"sell",Decimal(".1")*traders*rounds,100)
        clients=[e.trader("device-match-"+str(i))[0] for i in range(traders)]
        peer=stack.enter_context(second_service(f))
        gate=Barrier(accounts*2+traders+readers)
        def decide(i):
            t,uid,rid,_=people[i//2]
            gate.wait();at=time.monotonic();receipt=deny((f,peer)[i%2],t,rid)
            assert receipt["owner"]==uid and receipt["state"]=="declined"
            return receipt["event"],(time.monotonic()-at)*1000
        def read(i):
            gate.wait();latencies=[]
            for j in range(rounds):
                t,uid,rid,_=people[(i+j)%accounts]
                service=(f,peer)[j%2];at=time.monotonic()
                if j%2:
                    page=pending(service,t)
                    assert page["owner"]==uid and all(r["id"]==rid for r in page["items"])
                else:
                    page=service.api("/auth/security",t)
                    assert page["owner"]==uid and all(not r["request"] or r["request"]["id"]==rid for r in page["events"])
                latencies.append((time.monotonic()-at)*1000)
            return latencies
        def trade(i):
            gate.wait()
            for j in range(rounds):
                r=(f,peer)[j%2].cmd(clients[i],"order",venue="perp",symbol="SOL",side="buy",type="limit",price="100",quantity=".1",leverage=10)
                assert r["state"]=="filled"
        with ThreadPoolExecutor(gate.parties) as pool:
            decisions=[pool.submit(decide,i) for i in range(accounts*2)]
            views=[pool.submit(read,i) for i in range(readers)]
            fills=[pool.submit(trade,i) for i in range(traders)]
            results=[job.result() for job in decisions]
            read_times=[v for job in views for v in job.result()]
            for job in fills:job.result()
        assert len({event for event,_ in results})==accounts
        for t,_,_,oid in people:
            assert e.case.wallet(t,"spot",field="held")==19 and pending(f,t)["items"]==[]
            assert f.api("/orders/receipt?order="+oid,t)["detail"]["state"]=="open"
        e.case.wait_for(lambda:f.api("/staff/auth/device-activity/audit",e.admin)["sent"]==accounts,45)
        activity=command(f,"audit-device-activity")
        assert (activity["declined"],activity["notices"],activity["mismatches"])==(accounts,accounts,0)
        assert len(list((f.path/"mailbox").glob("device-event-*.eml")))==accounts
        assert command(f,"audit-wallets")["mismatches"]==0
        print(json.dumps(dict(clients=gate.parties,services=2,owners=accounts,denialRetries=accounts,notices=accounts,reads=readers*rounds,
            independentFills=traders*rounds,reservedUSDT=accounts*19,decline=stats([v for _,v in results]),read=stats(read_times),mismatches=0)))


if __name__=="__main__":main()
