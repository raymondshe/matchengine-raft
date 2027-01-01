"""Concurrent real-platform receiving snapshots, wallet reads, account changes and verified escrow releases."""
import argparse
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier

from load_market import stats
from test_c2c_ads import AdHelpers
from test_c2c_payees import ROOT,change,ref,save

def main(shops,each):
    case=AdHelpers()
    case.setUp()
    f=case.f
    rails=('bank','alipay','wechat')
    def fields(i,rail,rev):
        if rail=='bank':return dict(bank='QA Bank',account=str(620000000000+i*10+rev))
        token=f'Sample-{i}-{rev}'
        return dict(account=f'qa-{rail}-{token}',qr=('wxp://' if rail=='wechat' else 'https://qr.alipay.com/')+token)
    actors=[]
    try:
        for i in range(shops):
            seller,mid=case.merchant('payee-load-shop')
            buyer,bid,_=case.user('payee-load-buyer')
            methods={r:save(f,seller,change(r,fields=fields(i,r,1))) for r in rails}
            qty=Decimal(1)+Decimal(i)/100
            ad=f.cmd(seller,'ad',side='sell',price='7.15',quantity=str(qty*(each+10)),minimum=str(qty),maximum=str(qty),
                     methods=list(rails),payMethods={r:ref(m) for r,m in methods.items()})['id']
            actors.append((seller,mid,buyer,bid,ad,methods,qty))
        gate=Barrier(shops*3)
        def work(number):
            i,task=divmod(number,3)
            s,mid,b,bid,ad,methods,qty=actors[i]
            gate.wait(timeout=30)
            elapsed={}
            def measure(label,op):
                at=time.monotonic()
                value=op()
                elapsed.setdefault(label,[]).append((time.monotonic()-at)*1000)
                return value
            if task==0:
                for j in range(each):
                    rail=rails[j%3]
                    if j%2:
                        quote=measure('quote',lambda:case.preview(b,str(qty),'USDT','buy',rail))
                        assert quote['ad']==ad
                        ack=measure('new_order',lambda:case.place(b,quote,want=(200,409)))
                        if 'id' not in ack:
                            assert '收款资料已变化' in ack['error'],ack
                            quote=measure('quote',lambda:case.preview(b,str(qty),'USDT','buy',rail))
                            assert quote['ad']==ad
                            ack=measure('new_order',lambda:case.place(b,quote))
                        order=ack['id']
                    else:
                        order=measure('new_order',lambda:f.cmd(b,'p2p_order',ad=ad,quantity=str(qty),channel=rail))['id']
                    first=measure('receipt',lambda:case.read(b,order))['receivingMethod']
                    assert first['account']==fields(i,rail,first['revision'])['account']
                    if rail!='bank':
                        result=measure('qr',lambda:f.api('/c2c/orders/'+order+'/payment-qr',b))
                        assert (result['revision'],result['order'],result['owner'])==(first['revision'],order,bid)
                    measure('manual_mark',lambda:f.cmd(b,'p2p_step',id=order,step='paid',payerReference='qa-reconciled-offline'))
                    assert case.read(s,order)['receivingMethod']==first
                    measure('verified_release',lambda:f.release(s,order))
                    private=case.read(b,order)['receivingMethod']
                    assert 'account' not in private and not private['hasQr']
            elif task==1:
                for j in range(each):
                    items=measure('masked_list',lambda:f.api(ROOT,s))['items']
                    assert len(items)==3 and all('qr' not in m and 'account' not in m for m in items)
                    measure('market',lambda:case.market(channel=rails[j%3],more='&owner='+mid))
                    measure('order_history',lambda:f.api('/c2c/orders?limit=10',b))
            else:
                for r in rails:
                    value=measure('verified_edit',lambda:save(f,s,change(r,action='edit',current=methods[r],fields=fields(i,r,2))))
                    assert value['revision']==2
                for j in range(each):
                    report=measure('merchant_ad',lambda:case.terms(s,ad))
                    assert all(m['revision']==2 for m in report['payMethods'].values())
            return elapsed
        begin=time.monotonic()
        with ThreadPoolExecutor(shops*3) as pool: results=list(pool.map(work,range(shops*3)))
        runtime=time.monotonic()-begin
        samples={}
        for group in results:
            for label,values in group.items():samples.setdefault(label,[]).extend(values)
        audit=case.audit()['summary'];assert audit['mismatches']==0 and audit['routedOrders']==shops*each
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT count(*) FROM p2p_orders WHERE state='filled'").fetchone()[0]==shops*each
            assert db.execute('SELECT count(*) FROM c2c_order_payees').fetchone()[0]==shops*each
            assert db.execute('SELECT count(*) FROM c2c_payee_versions').fetchone()[0]==shops*6
            snapshots=dict(db.execute('SELECT revision,count(*) FROM c2c_order_payees GROUP BY revision ORDER BY revision'))
        for s,_,b,_,_,_,qty in actors:
            assert case.wallet(b)==each*qty and case.wallet(s,field='held')==10*qty
        case.tearDown()
        print(json.dumps(dict(clients=shops*3,shops=shops,orders=shops*each,settledUSDT=str(sum(row[-1]*each for row in actors)),seconds=round(runtime,2),
                revisions=snapshots,mismatches=audit['mismatches'],timing={k:stats(v) for k,v in samples.items()}),ensure_ascii=False))
    finally:case.doCleanups()

if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--shops',type=int,default=16);parser.add_argument('--each',type=int,default=24)
    args=parser.parse_args()
    main(args.shops,args.each)
