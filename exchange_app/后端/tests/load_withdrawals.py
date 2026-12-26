"""Thirty-two concurrent clients mix custody nonce reservations with spot orders and reads."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import json,sqlite3,threading,time,uuid
from test_withdrawals import Withdrawals
from load_market import stats

def main():
    c=Withdrawals();c.setUp()
    try:
        count=16;rounds=12
        seller,_,_=c.user('maker');c.credit(seller,3,native=True);c.move(seller,'spot',3,'ETH')
        c.order(seller,'sell','1.44','1000')
        jobs=[];buyers=[]
        for _ in range(count):
            token,_,_=c.user('mixed');c.credit(token,200,net='TRC20')
            q=c.challenge(token=token);row=c.action(q['item'],'confirm',c.proof(q),token);jobs.append(row)
            if len(buyers)<12:c.move(token,'spot',130);buyers.append(token)
        start=threading.Barrier(32)
        def work(i):
            start.wait();times=[]
            if i<16:
                ts=time.perf_counter();pkg=c.approve(jobs[i]);times.append((time.perf_counter()-ts)*1000)
                return 'prepare',times,pkg['intent']['nonce']
            if i<28:
                for _ in range(rounds):
                    ts=time.perf_counter();o=c.order(buyers[i-16],'buy','.01','1000',timeInForce='IOC')
                    times.append((time.perf_counter()-ts)*1000);assert o['filled']=='0.01'
                return 'order',times,None
            for _ in range(rounds):
                ts=time.perf_counter();rows=c.f.api('/withdrawals/staff?state=sign',c.admin)['items'];times.append((time.perf_counter()-ts)*1000)
                assert len({r['id'] for r in rows})==len(rows)
            return 'read',times,None
        with ThreadPoolExecutor(32) as e:out=list(e.map(work,range(32)))
        nonces=sorted(v for typ,_,v in out if typ=='prepare');assert nonces==list(range(7,7+count))
        report=c.f.api('/withdrawals/reconciliation',c.admin)['summary'];assert report['mismatches']==0
        with closing(sqlite3.connect(c.f.db)) as db:
            assert db.execute('SELECT COUNT(*) FROM fills').fetchone()==(144,)
            assert db.execute("SELECT COUNT(*),SUM(held) FROM wallets WHERE wallet='withdrawal'").fetchone()==(count,count*1284567800)
        c.tearDown()
        result={'clients':32,'reservedNonces':count,'fills':144,'privateQueueReads':48,'ledgerDifferences':0}
        result.update({k:stats([x for t,times,_ in out if t==k for x in times]) for k in ('prepare','order','read')})
        print(json.dumps(result))
    finally:c.doCleanups()
if __name__=='__main__':main()
