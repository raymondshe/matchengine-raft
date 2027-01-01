"""Measure normal C2C statement recording and protected release beside perpetual matching, across two Rust processes."""
from concurrent.futures import Future,ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
import json
import sqlite3
import time
import uuid

from load_market import stats
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service


def main():
    shops, readers, traders, rounds = 12, 6, 6, 16
    case = AdHelpers()
    case.setUp()
    try:
        f = case.f
        actors = []
        for i in range(shops):
            merchant, _ = case.merchant('statement-shop-'+str(i))
            buyer, _, _ = case.user('statement-buyer-'+str(i))
            ad = case.ad(merchant, '7', stock=str(rounds), high=str(rounds), rails=('bank','wechat','alipay'))
            actors.append((merchant,buyer,ad))
        def reserve(actor,j):
            merchant,buyer,ad=actor
            rail=('bank','alipay','wechat')[j%3]
            oid=f.cmd(buyer,'p2p_order',ad=ad,quantity='1',channel=rail)['id']
            reference='FIXTURE-'+oid
            f.cmd(buyer,'p2p_step',id=oid,step='paid',payerReference=reference)
            return oid,rail,reference,case.read(merchant,oid)['created']
        orders=[[Future() for _ in range(rounds)] for _ in actors]
        for i,actor in enumerate(actors):
            for j in range(2):orders[i][j].set_result(reserve(actor,j))
        market=actors[-1][0]
        case.move(market,'futures',200)
        case.order(market,'sell',str(traders*rounds/10),'100',sym='SOL',venue='perp',leverage=5)
        for m,_,_ in actors[:traders]:case.move(m,'futures',100)
        gate=Barrier(shops+readers+traders)
        writes,reads,fills=[],[],[]
        with second_service(f) as peer:
            def client(i):
                samples=[]
                gate.wait(30)
                for j in range(rounds):
                    api=(f,peer)[(i+j)%2]
                    actor=i%shops
                    merchant,buyer,_=actors[actor]
                    if i<shops and j>=2:
                        try:orders[actor][j].set_result(reserve(actors[actor],j))
                        except Exception as error:
                            orders[actor][j].set_exception(error)
                            raise
                    oid,rail,reference,created=orders[actor][j].result(timeout=30)
                    start=time.perf_counter()
                    if i<shops:
                        body=dict(id=oid,channel=rail,amount='7.00',reference=reference,received=created,
                                  source='statement',checked=True,revision=0)
                        nonce=uuid.uuid4().hex
                        receipt=api.cmd(merchant,'c2c_record_incoming',nonce=nonce,**body)
                        if j%4==0:
                            assert (peer if api is f else f).cmd(merchant,'c2c_record_incoming',nonce=nonce,**body)==receipt
                        release=uuid.uuid4().hex
                        proof=api.release_proof(merchant,oid,release)
                        (peer if api is f else f).cmd(merchant,'p2p_step',id=oid,step='release',verification=proof,nonce=release)
                    elif i<shops+readers:
                        data=api.api('/c2c/orders/'+oid,buyer)
                        assert data['id']==oid and all('reference' not in row for row in data['incoming']['history'])
                    else:
                        result=api.cmd(actors[i-shops-readers][0],'order',symbol='SOL',venue='perp',type='limit',side='buy',
                                       price='100',quantity='0.1',leverage=5)
                        assert result['filled']=='0.1'
                    samples.append((time.perf_counter()-start)*1000)
                return samples
            with ThreadPoolExecutor(shops+readers+traders) as pool:
                for i,samples in enumerate(pool.map(client,range(shops+readers+traders))):
                    (writes if i<shops else reads if i<shops+readers else fills).extend(samples)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT count(*),count(release_event) FROM c2c_incoming').fetchone()==(shops*rounds,shops*rounds)
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
            plan=str(db.execute("""EXPLAIN QUERY PLAN SELECT 1 FROM c2c_incoming WHERE seller='s' AND channel='bank'
                AND reference='test' AND (voided_ms IS NULL OR void_reason='reversed')""").fetchall())
            assert 'c2c_incoming_reference' in plan
        audit=case.audit()['summary']
        assert audit['incomingDifferences']==audit['mismatches']==0
        for _,b,_ in actors:assert case.wallet(b)==rounds
        case.f.cli('audit-wallets')
        case.tearDown()
        print(json.dumps(dict(clients=shops+readers+traders,processes=2,arrivals=len(writes),receipt_replays=shops*((rounds+3)//4),
            private_reads=len(reads),perp_fills=len(fills),record_challenge_release=stats(writes),order_read=stats(reads),
            perp_submission=stats(fills),ledger_differences=0)))
    finally:
        case.doCleanups()


if __name__=='__main__':
    main()
