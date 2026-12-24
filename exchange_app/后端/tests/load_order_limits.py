"""Measure two Rust writers admitting distinct and retried orders on privately funded accounts."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack,closing
import argparse
import json
import math
import random
import sqlite3
import time
import uuid

from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_order_limits import counts,rules,snapshot


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("--accounts",type=int,default=24)
    parser.add_argument("--workers",type=int,default=24)
    args=parser.parse_args()
    if not (2<=args.accounts<=128 and 2<=args.workers<=128):parser.error("use 2–128 accounts and workers")
    with ExitStack() as stack:
        e=FundedExchange(stack,capacity=args.accounts);f=e.f
        people=[]
        for i in range(args.accounts):
            t,uid,_=e.case.user("限额负载"+str(i))
            e.deposit(t,150)
            e.case.move(t,"spot",150)
            people.append((t,uid))
        rev=rules(f,e.admin,counts(4))["orderLimitRule"]["revision"]
        peer=stack.enter_context(second_service(f))
        ticket=dict(kind="order",venue="spot",wallet="spot",symbol="ETH",side="buy",type="limit",quantity=".01",price="1800",orderLimitRevision=rev)
        def batch(work):
            random.Random(23).shuffle(work)
            def one(item):
                i,t,nonce,read=item
                server=(f,peer)[i%2]
                start=time.monotonic()
                if read:
                    view=snapshot(server,t)
                    assert 0<=view["used"]["orders"]<=4 and view["used"]["orders"]+view["available"]["orders"]==4
                    return "read",time.monotonic()-start
                for retry in range(6):
                    r=server.api("/command",t,ticket,nonce,want=(200,422,429,503))
                    if "id" in r:return "accepted",time.monotonic()-start
                    if "名额不足" in r["error"]:return "full",time.monotonic()-start
                    time.sleep(.02*(retry+1))
                raise AssertionError("writer did not drain its queue")
            start=time.monotonic()
            with ThreadPoolExecutor(args.workers) as pool:results=list(pool.map(one,work))
            elapsed=time.monotonic()-start
            ms=sorted(t*1000 for _,t in results)
            return dict(requests=len(work),accepted=sum(k=="accepted" for k,_ in results),full=sum(k=="full" for k,_ in results),
                reads=sum(k=="read" for k,_ in results),rps=round(len(work)/elapsed,1),p95Ms=round(ms[math.ceil(.95*len(ms))-1],1))
        work=[]
        for t,_ in people:
            for j in range(8):
                n=uuid.uuid4().hex
                work.extend([(0,t,n,False),(1,t,n,False)])
                work.append((j,t,"",True))
        result=batch(work)
        assert result["accepted"]==len(people)*8 and result["full"]==len(people)*8 and result["reads"]==len(people)*8,result
        for t,_ in people:
            assert snapshot(peer,t)["used"]==counts(4)
            assert e.case.wallet(t,"spot",field="held")==72
            opened=[o["id"] for o in e.case.me(t)["orders"] if o["state"]=="open"]
            assert len(opened)==4
            peer.cmd(t,"cancel_order",id=opened[0])
        reuse=batch([(i,t,uuid.uuid4().hex,False) for i,(t,_) in enumerate(people)])
        assert reuse["accepted"]==len(people)
        with closing(sqlite3.connect(f.db)) as db:
            repeated=db.execute("SELECT uid,count(*),sum(CAST(json_extract(result,'$.orderCapacity.usedBefore.orders') AS INTEGER)) FROM commands WHERE json_type(result,'$.orderCapacity')='object' GROUP BY uid").fetchall()
            assert len(repeated)==len(people) and all((n,total)==(5,9) for _,n,total in repeated)
            plan=[r[-1] for r in db.execute("EXPLAIN QUERY PLAN SELECT sum(orders) FROM order_limit_components WHERE owner=? AND wallet='spot' AND symbol='ETH'",(people[0][1],))]
            assert any("SEARCH orders USING" in p and "order_limits_open_book" in p for p in plan),plan
        audit=command(f,"audit-order-limits")
        assert audit["mismatches"]==0 and command(f,"audit-wallets")["mismatches"]==0
        print(json.dumps(dict(accounts=len(people),workers=args.workers,services=2,aggregate=result,reuse=reuse,admissions=audit["admissions"],mismatches=0)))


if __name__=="__main__":main()
