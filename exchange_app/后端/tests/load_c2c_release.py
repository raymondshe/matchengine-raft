"""Concurrent merchant pages, protected releases, private receipts and perpetual matches."""
import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from queue import Queue

from load_market import stats
from test_c2c_reviews import ReviewHelpers


def main():
    case=ReviewHelpers()
    case.setUpClass()
    try:
        f=case.f
        shops, readers, traders, each=16,8,8,24
        actors=[case.users() for _ in range(shops)]
        receipts=[Queue() for _ in range(readers)]
        for m,_,buyer,_,_ in actors[:traders]:case.move(buyer,'futures',100)
        market=actors[-1][2];case.move(market,'futures',400)
        case.order(market,'sell','9.6','100',venue='perp',sym='SOL',leverage=5)
        gate=Barrier(shops+readers+traders)
        public_reads=[[] for _ in range(readers)]
        def work(i):
            gate.wait(timeout=20)
            samples=[]
            if i<shops:
                seller,_,buyer,_,ad=actors[i]
                for turn in range(each):
                    order=case.new(buyer,ad,'1',['bank','alipay','wechat'][turn%3])
                    f.cmd(buyer,'sandbox_pay',id=order)
                    if i<readers:receipts[i].put(order)
                    nonce=uuid.uuid4().hex
                    at=time.monotonic()
                    proof=f.release_proof(seller,order,nonce)
                    approved=f.cmd(seller,'p2p_step',step='release',id=order,verification=proof,nonce=nonce)
                    samples.append((time.monotonic()-at)*1000)
                    known=f.api('/c2c/operations/receipt',seller,{'action':'release','target':order},nonce)
                    assert known['item']==approved and known['status']=='posted'
            elif i<shops+readers:
                j=i-shops
                _,mid,_,_,ad=actors[j]
                previous=0
                for _ in range(each):
                    order=receipts[j].get(timeout=30)
                    at=time.monotonic()
                    r=f.api('/c2c/orders/'+order,actors[j][2]);samples.append((time.monotonic()-at)*1000)
                    assert r['owner']==actors[j][3] and (r['state'],r['destination']) in [('paid','escrow'),('filled','buyer')]
                    assert (len(r['movements'])==2)==(r['state']=='filled')
                    at=time.monotonic()
                    page=f.api('/c2c/market?minBond=100&owner='+mid)
                    public_reads[j].append((time.monotonic()-at)*1000)
                    shop=page['shop'];offer,=page['items']
                    assert (shop['id'],shop['bondPosted'],offer['id'],offer['owner'])==(mid,'100',ad,mid)
                    assert previous<=shop['completed30d']<=each and offer['completed30d']==shop['closed30d']==shop['completed30d']
                    previous=shop['completed30d']
            else:
                buyer=actors[i-shops-readers][2]
                for _ in range(each):
                    at=time.monotonic()
                    ack=case.order(buyer,'buy','.05','100',venue='perp',sym='SOL',leverage=5)
                    assert ack['filled']=='0.05';samples.append((time.monotonic()-at)*1000)
            return samples
        with ThreadPoolExecutor(shops+readers+traders) as pool:
            results=list(pool.map(work,range(shops+readers+traders)))
        total=shops*each
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT count(*) FROM c2c_order_events WHERE action='release' AND settled_to='buyer'").fetchone()==(total,)
            assert db.execute("SELECT count(*),count(DISTINCT order_id) FROM c2c_operations WHERE action='release' AND status='posted'").fetchone()==(total,total)
            assert db.execute("SELECT count(*) FROM c2c_release_challenges WHERE status='used'").fetchone()==(total,)
            assert db.execute("SELECT count(*) FROM sandbox_receipts WHERE refund_ref IS NULL").fetchone()==(total,)
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
            for _,mid,_,bid,_ in actors:
                assert db.execute("SELECT held FROM wallets WHERE uid=? AND wallet='funding' AND asset='USDT'",(mid,)).fetchone()==((80-each)*10**8,)
        report=f.api('/c2c/reconciliation',case.admin)
        assert report['summary']['mismatches']==0
        for _,mid,_,_,_ in actors:
            assert f.api('/c2c/market?owner='+mid)['shop']['completed30d']==each
        case.tearDown()
        print(json.dumps({'clients':shops+readers+traders,'protected_releases':total,'lookup_after_release':total,
            'private_snapshots':readers*each,'shop_reads':readers*each,'shop':stats(sum(public_reads,[])),
            'perp_fills':traders*each,'otp_and_release':stats(sum(results[:shops],[])),
            'receipt':stats(sum(results[shops:shops+readers],[])),'perp':stats(sum(results[shops+readers:],[])),'ledger_difference':0}))
    finally:
        case.doClassCleanups()


if __name__=='__main__':
    main()
