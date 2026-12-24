"""Create a real funded merchant catalog, then change terms, settle orders, trade and freeze it."""
import argparse
import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier

from load_market import stats
from test_c2c_ads import AdHelpers


class Sandbox(AdHelpers):
    sandbox=True


def main(count,rounds):
    c=Sandbox()
    c.setUp()
    try:
        f=c.f
        big,big_id=c.merchant('catalog-volume')
        reserve,reserve_id=c.merchant('standing-maker')
        rails=['alipay','wechat']
        def publish(i):
            return f.cmd(big,'ad',side='sell' if i%2==0 else 'buy',status='paused' if i%7==0 else 'online',
                price='7',minimum='.01',maximum='.02',quantity='.02',methods=['bank'])['id']
        started=time.perf_counter()
        with ThreadPoolExecutor(24) as pool:large=list(pool.map(publish,range(count)))
        preload=time.perf_counter()-started
        assert len(set(large))==count
        sample=c.terms(big,large[2])
        assert sample['quantity']=='0.02'
        bulk_held=Decimal(sum(i%2==0 and i%7!=0 for i in range(count)))*Decimal('.02')
        assert c.wallet(big,field='held')==bulk_held
        c.ad(reserve,'7.19',stock='240',high='20',rails=rails)
        makers=[];tokens={reserve_id:reserve}
        for i in range(6):
            t,uid=c.merchant('working-merchant')
            ad=c.ad(t,'7.05',stock='80',rails=rails)
            makers.append((t,ad));tokens[uid]=t
        clients=[]
        for i in range(10):
            t,_,_=c.user('catalog-customer');f.cmd(t,'sandbox_fund');clients.append(t)
            if i<8:c.move(t,'futures',100)
        c.move(reserve,'futures',100)
        perp=c.order(reserve,'sell',str(Decimal('.05')*8*rounds),'100',sym='SOL',venue='perp',leverage=5)
        gate=Barrier(32)
        def work(i):
            times=[];ids=[];conflicts=0
            gate.wait(timeout=30)
            for j in range(rounds):
                start=time.perf_counter()
                if i<6:
                    m,root=makers[i]
                    for action in ('pause','resume','edit'):
                        for attempt in range(80):
                            current=c.terms(m,root)
                            if action=='edit':
                                ack=c.edit(m,current,price=str(Decimal('7.01')+Decimal(j%10)/100),quantity='80',want=(200,409))
                            else:ack=c.manage(m,current,action,want=(200,409))
                            if ack.get('id'):break
                            conflicts+=1
                        else:raise AssertionError('merchant revision made no progress')
                        times.append((time.perf_counter()-start)*1000);start=time.perf_counter()
                elif i<16:
                    t=clients[i-6];rail=rails[(i+j)%2]
                    for attempt in range(80):
                        q=c.preview(t,'1',rail=rail)
                        ack=c.place(t,q,want=(200,409))
                        if ack.get('id'):break
                        conflicts+=1
                    else:raise AssertionError('whole-order quote made no progress')
                    times.append((time.perf_counter()-start)*1000)
                    oid=ack['id'];ids.append(oid)
                    f.cmd(t,'sandbox_pay',id=oid)
                    nonce=uuid.uuid4().hex;seller=tokens[q['merchant']]
                    f.cmd(seller,'p2p_step',id=oid,step='release',nonce=nonce,verification=f.release_proof(seller,oid,nonce))
                elif i<24:
                    page=f.api('/c2c/merchant/ads?owner='+big_id+'&state=online&limit=20',c.admin)
                    assert len(page['items'])==20 and page['next']
                    after=f.api('/c2c/merchant/ads?owner='+big_id+'&state=online&limit=20&before='+page['next'],c.admin)
                    assert not {a['id'] for a in page['items']}.intersection(a['id'] for a in after['items'])
                    shop=f.api('/c2c/market?owner='+big_id+'&side=buy&channel=bank&limit=1')
                    assert shop['shop']['sellAds']==int(bulk_held/Decimal('.02')) and shop['shop']['closed30d']==0
                    compact=f.api('/p2p/me?c2c=paged',big)
                    assert compact['ads']==compact['p2p']==[] and compact['bond']['openOrders']==0
                    times.append((time.perf_counter()-start)*1000)
                else:
                    ack=c.order(clients[i-24],'buy','.05','100',sym='SOL',venue='perp',leverage=5)
                    assert ack['filled']=='0.05';times.append((time.perf_counter()-start)*1000)
            return times,ids,conflicts
        started=time.perf_counter()
        with ThreadPoolExecutor(32) as pool:batch=list(pool.map(work,range(32)))
        duration=time.perf_counter()-started
        orders={oid for _,ids,_ in batch for oid in ids}
        assert len(orders)==10*rounds
        open_orders=[f.cmd(clients[i],'p2p_order',ad=large[k],quantity='.01',channel='bank')['id'] for i,k in enumerate([2,4,6,8,10])]
        f.cmd(clients[0],'sandbox_pay',id=open_orders[0])
        concurrent_maker=c.order(reserve,'sell',str(Decimal('.05')*8*rounds),'101',sym='SOL',venue='perp',leverage=5)
        freeze_gate=Barrier(9)
        def trade_during_freeze(i):
            freeze_gate.wait(timeout=10)
            if i==8:
                start=time.perf_counter()
                f.cmd(c.admin,'user_control',target=big_id,field='frozen',value=True,reason='整户复核压测')
                return start,time.perf_counter()
            time.sleep(.015)
            spans=[]
            for j in range(rounds):
                start=time.perf_counter()
                ack=c.order(clients[i],'buy','.05','101',sym='SOL',venue='perp',leverage=5)
                assert ack['filled']=='0.05'
                spans.append((start,time.perf_counter()))
            return spans
        with ThreadPoolExecutor(9) as pool:concurrent=list(pool.map(trade_during_freeze,range(9)))
        begun,finished=concurrent[-1]
        spans=[span for client in concurrent[:-1] for span in client]
        freeze=(finished-begun)*1000
        freeze_latency=stats([(end-start)*1000 for start,end in spans])
        completions=sum(begun<=end<=finished for _,end in spans)
        if count>=10000:
            assert completions>0,'large merchant cleanup blocked every unrelated contract until the final response'
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='funding' AND asset='USDT'",(big_id,)).fetchone()==(89995000000,5000000)
            assert db.execute("SELECT COUNT(*) FROM c2c_ad_editions WHERE owner=? AND state='closed'",(big_id,)).fetchone()==(count,)
            assert db.execute("SELECT COUNT(*) FROM c2c_ad_changes WHERE action='restriction'").fetchone()==(count,)
            assert db.execute("SELECT COUNT(*) FROM c2c_ad_changes v JOIN movements m ON m.ref=v.ref WHERE action='restriction' AND m.held_delta=v.hold_delta").fetchone()==(int(bulk_held/Decimal('.02')),)
            assert db.execute("SELECT count(*) FROM p2p_orders WHERE state='disputed'").fetchone()==(5,)
            assert db.execute("SELECT count(*) FROM p2p_orders WHERE state='filled'").fetchone()==(len(orders),)
            assert db.execute("SELECT count(*) FROM fills WHERE sell=?",(perp['id'],)).fetchone()==(rounds*8,)
            assert db.execute("SELECT count(*) FROM fills WHERE sell=?",(concurrent_maker['id'],)).fetchone()==(rounds*8,)
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
        report=c.audit()['summary'];assert report['mismatches']==0 and report['adDifferences']==0
        # Aggregate checks read the database directly, independent of web-profile result sizes.
        c.tearDown()
        def latency(rows):return stats([v for samples,_,_ in rows for v in samples])
        print(json.dumps(dict(clients=32,created_ads=count,preload_s=round(preload,3),seconds=round(duration,3),
            edited_paused_resumed=6*3*rounds,settled=len(orders),perp_fills=8*rounds,
            private_pages=16*rounds,public_shops=8*rounds,compact_profiles=8*rounds,repriced_retries=sum(r[2] for r in batch),
            manage=latency(batch[:6]),checkout=latency(batch[6:16]),pages_and_profile=latency(batch[16:24]),perp=latency(batch[24:]),
            bulk_freeze_ms=round(freeze,2),overlapping_perp_fills=8*rounds,completed_before_freeze_response=completions,overlapping_order=freeze_latency,retained_orders=5,retained_usdt='0.05',ad_events=report['adChanges'],differences=report['mismatches'])))
    finally:c.doCleanups()


if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--background-ads',type=int,default=30000)
    parser.add_argument('--rounds',type=int,default=6)
    args=parser.parse_args()
    if not 60<=args.background_ads<=60000 or not 1<=args.rounds<=10:parser.error('广告数须在 60 至 60000 之间，轮数须在 1 至 10 之间')
    main(args.background_ads,args.rounds)
