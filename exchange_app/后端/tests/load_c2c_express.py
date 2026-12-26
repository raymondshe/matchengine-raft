"""Funded HTTP express checkouts and best-price reads in a dense multi-channel C2C book."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from decimal import Decimal
import json
import sqlite3
import time
import uuid

from load_market import stats
from test_c2c_reviews import ReviewHelpers

S=10**8


def main():
    case=ReviewHelpers();case.setUpClass()
    try:
        f=case.f
        merchant,mid,buyer,_,_=case.users()
        rails=['alipay','bank','wechat'];n_ads=30000
        def ad(side,price,amount):
            return f.cmd(merchant,'ad',side=side,price=str(price),minimum='1',maximum='20',quantity=str(amount),methods=rails)['id']
        bid=ad('buy','7.13',200)
        # A large imported buy book has no USDT inventory until individual sellers accept an order.
        with closing(sqlite3.connect(f.db)) as db, db:
            rows=[(str(uuid.UUID(int=i+1)),mid,(8+i%101)*S) for i in range(n_ads)]
            db.executemany("INSERT INTO ads(id,owner,side,price,remaining,minimum,maximum,method,payinfo,active,created) VALUES(?,?,'buy',?,5000000000,100000000,2000000000,'银行卡','',1,1000)",rows)
            db.executemany("INSERT INTO c2c_ad_channels(ad,channel) VALUES(?,'bank')",[(key,) for key,_,_ in rows])
        writers,readers,traders,rounds=12,12,8,6
        # The original sale ad has room for all 72 requested orders, at 7 CNY each.
        takers=[]
        for i in range(writers):
            u,_,_=case.user('express-load');f.cmd(u,'sandbox_fund');takers.append(u)
            if i<traders:case.move(u,'futures',100)
        case.move(merchant,'futures',100)
        maker=case.order(merchant,'sell',str(Decimal('.05')*traders*rounds),100,venue='perp',sym='SOL',leverage=5)
        barrier=Barrier(writers+readers+traders)
        def work(i):
            samples=[];ids=[]
            barrier.wait(timeout=30)
            for j in range(rounds):
                before=time.perf_counter()
                if i<writers:
                    u=takers[i];rail=rails[(i+j)%3]
                    q=f.api('/c2c/express/quote',u,dict(side='buy',unit='USDT',amount='1',channel=rail))['quote']
                    assert q['fiat']=='7' and q['channel']==rail
                    nonce=uuid.uuid4().hex
                    protected={**q['receiving'],'quoteId':q['id']}
                    assert protected['stage']=='quote' and protected['kind']=='sandbox'
                    body=dict(ad=q['ad'],quantity=q['quantity'],expectedPrice=q['price'],channel=rail,expressQuote=q['proof'],expressReceiving=protected)
                    booked=f.cmd(u,'p2p_order',nonce=nonce,**body)
                    assert booked['expressReceiving']==protected
                    oid=booked['id']
                    samples.append((time.perf_counter()-before)*1000)
                    assert f.cmd(u,'p2p_order',nonce=nonce,**body)['id']==oid
                    f.cmd(u,'sandbox_pay',id=oid)
                    release=uuid.uuid4().hex
                    f.cmd(merchant,'p2p_step',id=oid,step='release',nonce=release,verification=f.release_proof(merchant,oid,release))
                    ids.append(oid)
                elif i<writers+readers:
                    # 30,000 higher bids accept only bank transfer; use the highest whole matching WeChat bid.
                    r=f.api('/c2c/express/quote',buyer,dict(side='sell',unit='CNY',amount='71.30',channel='wechat'))['quote']
                    assert (r['ad'],r['quantity'],r['fiat'])==(bid,'10','71.3')
                    samples.append((time.perf_counter()-before)*1000)
                else:
                    u=takers[i-writers-readers]
                    ack=case.order(u,'buy','.05','100',venue='perp',sym='SOL',leverage=5)
                    assert ack['filled']=='0.05'
                    samples.append((time.perf_counter()-before)*1000)
            return samples,ids
        started=time.perf_counter()
        with ThreadPoolExecutor(writers+readers+traders) as pool:result=list(pool.map(work,range(writers+readers+traders)))
        elapsed=time.perf_counter()-started
        unique=set(k for _,keys in result for k in keys)
        assert len(unique)==writers*rounds
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT COUNT(*),COUNT(DISTINCT quote_id) FROM c2c_express_orders').fetchone()==(len(unique),len(unique))
            assert db.execute('SELECT count(*) FROM c2c_open_takers').fetchone()==(0,)
            assert db.execute('SELECT count(*) FROM sandbox_receipts').fetchone()==(len(unique),)
            assert db.execute("SELECT count(*) FROM fills WHERE sell=?",(maker['id'],)).fetchone()==(traders*rounds,)
            assert db.execute("SELECT held FROM wallets WHERE uid=? AND wallet='funding' AND asset='USDT'",(mid,)).fetchone()==((80-len(unique))*S,)
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
        audit=f.api('/c2c/reconciliation',case.admin)['summary']
        assert audit['expressOrders']==audit['expressReceivingAtQuote']==len(unique) and audit['expressReceivingDifferences']==audit['mismatches']==0
        case.tearDown()
        def latency(batch):return stats([t for samples,_ in batch for t in samples])
        print(json.dumps(dict(clients=writers+readers+traders,background_ads=n_ads,settled=len(unique),fiat_rails=3,
            best_quotes=rounds*readers,perp_fills=rounds*traders,seconds=round(elapsed,3),
            quote_and_checkout=latency(result[:writers]),best_quote=latency(result[writers:writers+readers]),
            perp=latency(result[writers+readers:]),ledger_difference=audit['mismatches'])))
    finally:case.doClassCleanups()


if __name__=='__main__':main()
