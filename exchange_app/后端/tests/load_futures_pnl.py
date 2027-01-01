"""Trade concurrently against a real funded order while paging immutable daily income."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from decimal import Decimal as D
from threading import Barrier,Event,Lock
from urllib.parse import urlencode
import argparse
import json
import time
import uuid
from run_insurance_settlements import FundedExchange
from load_market import stats


def run(writers,readers,count):
    n=writers*count
    with ExitStack() as stack:
        e=FundedExchange(stack,capacity=writers+2)
        f,case=e.f,e.case
        maker,uid,_=e.trader('maker-income',2*n)
        accounts=[e.trader('pnl-reader-'+str(i),2*count)[0] for i in range(writers)]
        f.cmd(e.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=200,takerPpm=500,expected='0')
        case.wait_for(lambda:(f.api('/market?venue=perp&symbol=SOL')['mark'] or {}).get('fresh'))
        order=e.order(maker,'sell',D('.1')*n,100)['id']
        gate=Barrier(writers+readers)
        started=Event()
        posted=0
        lock=Lock()
        # Select an accounting zone whose midnight cannot split this run.
        zone='UTC' if 600<time.time()%86400<85800 else 'UTC+8'
        path='/positions/pnl?'+urlencode(dict(period='90d',asset='USDT',zone=zone))

        def writer(i):
            nonlocal posted
            gate.wait()
            for k in range(count):
                nonce=uuid.uuid4().hex
                def submit():
                    return case.order(accounts[i],'buy','0.1',100,sym='SOL',venue='perp',leverage=10,timeInForce='IOC',nonce=nonce)
                r=submit()
                assert r['state']=='filled'
                with lock:
                    posted+=1
                    if posted>=min(125,n//4):started.set()
                if k%16==0:assert submit()==r

        def check(reader):
            args=path+('&scope=platform&uid='+uid if reader==e.admin else '')
            at=time.monotonic()
            r=f.api(args,reader)
            elapsed=(time.monotonic()-at)*1000
            d=r['days'][-1]
            k=d['incomeCount']
            assert r['owner']==uid and r['totals']['incomeCount']==k and r['activeDays']==1
            assert D(d['settled'])==0 and D(d['commission'])==D('.002')*k
            assert D(d['closing'])==2*n-D('.002')*k==D(d['free'])+D(d['held'])
            assert D(d['pnl'])==D(d['cumulative'])==-D(d['commission'])
            return d,elapsed

        def page(reader,d,full=False):
            opts=dict(day=d['day'],asset='USDT',zone=zone,snapshot=d['snapshot'],category='income',limit=50 if full else 5)
            if reader==e.admin:opts.update(scope='platform',uid=uid)
            seen=[]
            while True:
                rows=f.api('/positions/pnl/entries?'+urlencode(opts),reader)
                assert rows['snapshot']==d['snapshot'] and rows['owner']==uid
                for v in rows['items']:
                    assert (v['category'],v['amount'],v['order'])==('commission','-0.002',order)
                    seen.append(int(v['seq']))
                if not rows['next'] or (not full and len(seen)>=10):break
                opts['before']=rows['next']
            assert sorted(set(seen),reverse=True)==seen
            assert len(seen)==(d['incomeCount'] if full else min(10,d['incomeCount']))
            return seen

        def reader(i):
            gate.wait()
            assert started.wait(60)
            token=maker if i%2 else e.admin
            times=[]
            d,_=check(token)
            first=page(token,d,True)
            for k in range(12):
                row,ms=check(token)
                times.append(ms)
                assert row['incomeCount']>=d['incomeCount']
                page(token,row)
            return token,d,first,times

        with ThreadPoolExecutor(writers+readers) as pool:
            jobs=[pool.submit(writer,i) for i in range(writers)]
            reads=[pool.submit(reader,i) for i in range(readers)]
            for w in jobs:w.result()
            sampled=[r.result() for r in reads]
        for token,d,prior,_ in sampled:assert prior==page(token,d,True)
        final,_=check(maker)
        assert final['incomeCount']==n
        assert len(page(maker,final,True))==n
        assert any(d['incomeCount']<n for _,d,_,_ in sampled)
        assert D(final['free'])==case.wallet(maker,'futures') and D(final['held'])==case.wallet(maker,'futures',field='held')
        for t in accounts:
            v=f.api(path,t)['totals']
            assert v['incomeCount']==count and D(v['commission'])==D('.005')*count
            assert D(v['closing'])==case.wallet(t,'futures')+case.wallet(t,'futures',field='held')
        audit=f.api('/fees/audit',e.admin)
        assert (audit['mismatches'],audit['entries'])==(0,2*n)
        f.cli('audit-wallets')
        case.tearDown()
        print(json.dumps(dict(fills=n,clients=writers+readers,distinctAccounts=writers+1,reads=readers*12,
           retries=writers*((count+15)//16),fees=audit['entries'],mismatches=audit['mismatches'],
           openIncome=final['pnl'],pinnedEntries=[len(items) for _,_,items,_ in sampled],
           report=stats([ms for _,_,_,readings in sampled for ms in readings]))))


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--writers',type=int,default=16)
    parser.add_argument('--readers',type=int,default=6)
    parser.add_argument('--count',type=int,default=64)
    args=parser.parse_args()
    assert 1<=args.writers<=30 and 1<=args.readers<=24 and 16<=args.count<=512
    run(args.writers,args.readers,args.count)
