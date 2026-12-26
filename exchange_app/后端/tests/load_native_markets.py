"""Take funded liquidity in three books while market readers and real deposit confirmations share one Rust process."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier
import json,sqlite3,time
from native_fixture import NativeFixture
from test_platform import PlatformCase
from load_market import stats

def main():
    case=PlatformCase()
    case.setUpClass()
    f=case.f;n=NativeFixture(f)
    try:
        # The price, lot size and chain precision vary while every participant spends the same USDT wallet.
        markets=[('BTC','BTC',60000,'.0001',8),('BSC','BNB',400,'.02',18),('SOL','SOL',100,'.08',9)]
        maker,mid,_=case.user('native-depth')
        clients=24;rounds=18;per_market=clients*rounds//3
        for net,coin,price,q,digits in markets:
            a=n.assign(case,maker,net,mid)
            vol=Decimal(q)*per_market
            tx=n.create(net,a,int(vol*10**digits),auto=False)
            if net=='BTC':n.heights[net]+=5
            f.verify(maker,net,tx);case.move(maker,'spot',vol,coin)
            case.order(maker,'sell',str(vol),price,sym=coin)
        users=[]
        for i in range(clients):
            t,_,_=case.user('native-load-'+str(i));case.credit(t,200);case.move(t,'spot',200);users.append(t)
        recv,uid,_=case.user('native-deposits');a=n.assign(case,recv,'BSC',uid)
        transfers=[n.create('BSC',a,10**13+i,auto=False) for i in range(32)]
        barrier=Barrier(32)
        def work(i):
            kind='order' if i<24 else 'read' if i<28 else 'confirm'
            times=[];barrier.wait()
            if kind=='order':
                for j in range(rounds):
                    _,coin,price,q,_=markets[(i+j)%3];ts=time.perf_counter()
                    r=case.order(users[i],'buy',q,price,sym=coin,timeInForce='IOC')
                    times.append((time.perf_counter()-ts)*1000);assert Decimal(r['filled'])==Decimal(q)
            elif kind=='read':
                for j in range(24):
                    _,coin,price,_,_=markets[(i+j)%3];ts=time.perf_counter()
                    r=f.api('/market?symbol='+coin);times.append((time.perf_counter()-ts)*1000)
                    assert all(Decimal(x['price'])==price for x in r['fills'])
            else:
                for tx in transfers[i-28::4]:
                    for _ in range(2):
                        ts=time.perf_counter();f.verify(recv,'BSC',tx);times.append((time.perf_counter()-ts)*1000)
            return kind,times
        with ThreadPoolExecutor(32) as ex:rows=list(ex.map(work,range(32)))
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM fills").fetchone()[0]==clients*rounds
            aggregate=[]
            for _,coin,price,q,_ in markets:
                count,qty,cash=db.execute("SELECT COUNT(*),SUM(quantity),SUM(quantity*(price/100000000)) FROM fills WHERE symbol=?",(coin,)).fetchone()
                assert count==per_market and Decimal(qty)/10**8==Decimal(q)*count and cash==qty*price
                aggregate.append([coin,count])
            assert db.execute("SELECT COUNT(*) FROM native_deposit_receipts WHERE uid=?",(uid,)).fetchone()==(32,)
            assert db.execute("SELECT COUNT(*) FROM orders WHERE state='open' OR reserve<>0").fetchone()==(0,)
            assert db.execute('PRAGMA foreign_key_check').fetchall()==[]
        assert case.wallet(recv,'funding','BNB')==Decimal('.00032')
        assert case.f.api('/deposits/native?network=BSC&limit=1',recv)['items'][0]['remainder'] in (
            # Concurrent completions need not follow the chain's transaction order.
            '0.000000000000000496',)
        case.tearDown()
        result={'clients':32,'fills':aggregate,'confirmRequests':64,'confirmedTransfers':32,'reads':96,'ledgerDifferences':0}
        result.update({k:stats([t for kind,times in rows if kind==k for t in times]) for k in ('order','read','confirm')})
        print(json.dumps(result))
    finally:
        case.doClassCleanups();n.close()
if __name__=='__main__':main()
