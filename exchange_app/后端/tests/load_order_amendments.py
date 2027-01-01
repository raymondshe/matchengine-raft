"""Concurrent chart amendments, fills, receipts and depth against one disposable funded book."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier
import json
import sqlite3
import time
from load_market import stats
from test_platform import PlatformCase

def main():
    case=PlatformCase();case.setUpClass()
    try:
        writers,readers,rounds=24,8,24
        accounts=[]
        for i in range(8):
            token,uid,_=case.user('amendbench');case.credit(token,6000);case.move(token,'spot',6000);accounts.append((token,uid))
        seller,_,_=case.user('amendmaker');case.credit(seller,2,native=True);case.move(seller,'spot',2,'ETH')
        seller_order=case.order(seller,'sell','2',2001)['id']
        orders=[]
        for i in range(writers):
            t,uid=accounts[i%8];px='1980';oid=case.order(t,'buy','.1',px)['id']
            orders.append(dict(id=oid,revision='0',price=px,remaining='0.1',quantity='0.1'))
        ready=Barrier(writers+readers)
        def run(i):
            token,uid=accounts[i%8];samples=[];accepted=[];ready.wait(timeout=20)
            if i<writers:
                current=orders[i].copy()
                for j in range(rounds):
                    # Original price changes and quantity reductions alternate. The final replacement
                    # takes exactly .01 ETH from the funded maker at its executable ask.
                    px='2001' if j==rounds-1 else str(1980+(j//2+1)%3) if j%2==0 else current['price']
                    left='0.01' if j==rounds-1 else '0.10' if j%2==0 else '0.09'
                    at=time.perf_counter()
                    r=case.f.cmd(token,'amend_order',id=current['id'],venue='spot',symbol='ETH',wallet='spot',
                        expected={k:current[k] for k in ('revision','price','remaining','quantity')},remaining=left,price=px)
                    samples.append((time.perf_counter()-at)*1000)
                    assert r['originalId']==current['id'] and r['filled']==('0.01' if j==rounds-1 else '0')
                    assert (r['id']==current['id'])==(r['method']=='keep')
                    accepted.append(r['revision']);current={k:r[k] for k in ('id','revision','price','remaining','quantity')}
            else:
                for _ in range(rounds):
                    at=time.perf_counter()
                    rows=case.f.api('/orders/amendments?limit=20',token)
                    assert rows['owner']==uid and all(r['wallet']=='spot' for r in rows['items'])
                    book=case.f.api('/depth?source=venue-spot&symbol=ETHUSDT')
                    assert Decimal(book['asks'][0][1])>=2-Decimal(writers)/100
                    samples.append((time.perf_counter()-at)*1000)
            return samples,accepted
        at=time.perf_counter()
        with ThreadPoolExecutor(max_workers=writers+readers) as pool:results=list(pool.map(run,range(writers+readers)))
        elapsed=time.perf_counter()-at
        expected=set(sum((r[1] for r in results),[]));assert len(expected)==writers*rounds
        visited=set();fill_sequences=set()
        for t,uid in accounts:
            path='/orders/amendments?limit=7';cursor=''
            while True:
                page=case.f.api(path+('&before='+cursor if cursor else ''),t)
                assert page['owner']==uid
                for r in page['items']:
                    assert r['revision'] not in visited;visited.add(r['revision'])
                    if r.get('fillDetails'):
                        tape=case.f.api('/orders/amendments/fills?revision='+r['revision'],t)
                        assert (tape['owner'],tape['order'],tape['revision'])==(uid,r['id'],r['revision'])
                        assert len(tape['items'])==1 and tape['next'] is None
                        fill=tape['items'][0]
                        assert (fill['price'],fill['quantity'],fill['amount'],fill['role'])==('2001','0.01','20.01','taker')
                        assert fill['seq'] not in fill_sequences;fill_sequences.add(fill['seq'])
                cursor=page['next']
                if not cursor:break
            assert case.wallet(t,'spot','USDT','held')==0
        assert visited==expected and len(fill_sequences)==writers
        with closing(sqlite3.connect(case.f.db)) as db:
            assert db.execute('SELECT COUNT(*),SUM(quantity) FROM fills WHERE sell=?',(seller_order,)).fetchone()==(writers,writers*1000000)
            assert db.execute('SELECT COUNT(*) FROM orders WHERE state=\'open\'').fetchone()==(1,)
            assert db.execute('PRAGMA foreign_key_check').fetchone() is None
        case.tearDown()
        print(json.dumps(dict(writers=writers,readers=readers,amendments=len(visited),read_pairs=readers*rounds,fills=writers,elapsed_s=round(elapsed,3),amend=stats(sum((r[0] for r in results[:writers]),[])),history_and_depth=stats(sum((r[0] for r in results[writers:]),[])))))
    finally:case.doClassCleanups()
if __name__=='__main__':main()
