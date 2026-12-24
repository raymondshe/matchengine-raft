"""Funded concurrent chart tickets, private receipts, candle reads and reconciliation."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
from threading import Barrier
import json
import sqlite3
import time

from test_platform import PlatformCase
from load_market import stats


def main():
    c=PlatformCase();c.setUpClass()
    try:
        writers,readers,rounds=24,8,24
        accounts=[]
        for _ in range(8):
            t,uid,_=c.user('ticketload');c.credit(t,12000);c.move(t,'spot',12000);accounts.append((t,uid))
        seller,_,_=c.user('ticketasks');c.credit(seller,9,native=True);c.move(seller,'spot',9,'ETH')
        c.order(seller,'sell','1.44',2000)
        maker=c.order(seller,'sell','4',2001)['id']
        now=int(time.time())//3600*3600000
        start=Barrier(writers+readers)
        def work(i):
            samples=[];orders=[];t,uid=accounts[i%8];start.wait(20)
            for j in range(rounds):
                at=time.perf_counter()
                if i<writers:
                    policy=('POST_ONLY','FOK','IOC','FOK')[j%4]
                    qty=('0.01','0.01','0.012','0.02')[j%4]
                    price=('1980','2001','2001','1970')[j%4]
                    fields={'kind':'limit_maker'} if policy=='POST_ONLY' else {'timeInForce':policy}
                    chart=dict(symbol='ETHUSDT',source='venue-spot',interval='1h',openTime=now,field='cursor',price=price)
                    result=c.order(t,'buy',qty,price,chartPrice=chart,**fields)
                    assert result['timeInForce']==policy
                    assert result['state']==('open','filled','filled','expired')[j%4]
                    orders.append((result['id'],uid,policy,result['filled']))
                else:
                    rows=c.f.api('/orders/history?limit=7',t)
                    assert rows['owner']==uid
                    if rows['items']:
                        oid=rows['items'][0]['id'];r=c.f.api('/orders/receipt?order='+oid,t);detail=r['detail']
                        assert r['owner']==uid and detail['id']==oid and detail['chartPrice']['symbol']=='ETHUSDT'
                        assert sum((D(v['quantity']) for v in r['items']),D(0))==D(detail['filled'])
                    market=c.f.api('/market?venue=spot&symbol=ETH')
                    assert sum(D(v['quantity']) for v in market['book']['sell'])<=D('5.44')
                samples.append((time.perf_counter()-at)*1000)
            return samples,orders
        begin=time.perf_counter()
        with ThreadPoolExecutor(max_workers=writers+readers) as pool:
            batches=list(pool.map(work,range(writers+readers)))
        elapsed=time.perf_counter()-begin
        expected={k:(uid,policy,q) for _,orders in batches for k,uid,policy,q in orders};seen=set()
        for t,uid in accounts:
            cursor=''
            while True:
                page=c.f.api('/orders/history?limit=17'+('&before='+cursor if cursor else ''),t)
                for x in page['items']:
                    assert (uid,x['timeInForce'],x['filled'])==expected[x['id']]
                    assert x['id'] not in seen;seen.add(x['id'])
                cursor=page['next']
                if not cursor:break
        assert seen==set(expected)
        with closing(sqlite3.connect(c.f.db)) as db:
            n,qty,amount=db.execute('SELECT COUNT(*),SUM(quantity),SUM(quantity/10000*(price/1000000)) FROM fills').fetchone()
            assert qty==316800000 and D(amount)/1000000==D('1.44')*2000+D('1.728')*2001
            assert db.execute('SELECT COUNT(*) FROM order_chart_origins').fetchone()[0]==writers*rounds
            assert db.execute("SELECT COUNT(*) FROM orders WHERE state='expired' AND reserve<>0").fetchone()[0]==0
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
        assert c.f.api('/orders/receipt?order='+maker,seller)['detail']['remaining']=='2.272'
        assert sum(c.wallet(t,'spot','USDT','held') for t,_ in accounts)==D(144)*D('19.8')
        assert sum(c.wallet(t,'spot','ETH') for t,_ in accounts)==D('3.168')
        c.tearDown()
        print(json.dumps(dict(writers=writers,readers=readers,orders=len(seen),read_rounds=readers*rounds,
            fills=n,base='3.168',seconds=round(elapsed,3),command=stats(sum((r[0] for r in batches[:writers]),[])),
            read=stats(sum((r[0] for r in batches[writers:]),[])))))
    finally:c.doClassCleanups()
if __name__=='__main__':main()
