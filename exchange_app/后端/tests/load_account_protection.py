"""Concurrent funded account disables and replay while a different market matches real orders."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from threading import Barrier
import json
import secrets
import sqlite3
import time
import uuid

from run_insurance_settlements import FundedExchange
from load_market import stats


def main():
    accounts, resting, traders, readers, rounds=12,128,8,8,64
    with ExitStack() as stack:
        e=FundedExchange(stack,capacity=accounts+traders+4)
        f=e.f;case=e.case
        customers=[];ads=[]
        for i in range(accounts):
            token,uid,creds=case.user('protect-volume-'+str(i))
            e.deposit(token,1800)
            case.move(token,'spot',1500)
            f.cmd(token,'merchant_apply');f.cmd(e.admin,'merchant_review',target=uid,decision='approved',required='50',reason='隔离压测')
            f.cmd(token,'merchant_pledge',quantity='50')
            ads.append(f.cmd(token,'ad',side='sell',price='7.10',quantity='50',minimum='1',maximum='20',method='转账',payment='联调收款')['id'])
            customers.append((token,uid,creds))
        def seed(i):
            t=customers[i][0]
            for _ in range(resting):case.order(t,'buy','.005',1950)
            f.cmd(t,'p2p_order',ad=ads[(i+1)%accounts],quantity='10')
        with ThreadPoolExecutor(accounts) as pool:list(pool.map(seed,range(accounts)))
        maker,_,_=e.trader('independent-book')
        e.order(maker,'sell',Decimal('.1')*traders*rounds,100)
        takers=[e.trader('independent-'+str(i))[0] for i in range(traders)]
        devices=[secrets.token_hex(32) for _ in customers]
        forms=[dict(purpose='disable',email=c['email'],**f.email_proof('disable',c,d)) for (_,_,c),d in zip(customers,devices)]
        gate=Barrier(2*accounts+traders+readers)
        def stop(i):
            gate.wait();start=time.perf_counter()
            r=f.api('/auth/protection',data=forms[i],device=devices[i])
            return (time.perf_counter()-start)*1000,r
        def match(i):
            gate.wait();samples=[]
            for _ in range(rounds):
                start=time.perf_counter()
                assert e.order(takers[i],'buy','.1',100)['state']=='filled'
                samples.append((time.perf_counter()-start)*1000)
            return samples
        def read(i):
            gate.wait()
            for _ in range(rounds):
                if i%2:f.api('/market?symbol=ETH')
                else:f.api('/ads')
        with ThreadPoolExecutor(gate.parties) as pool:
            stops=[pool.submit(stop,i%accounts) for i in range(2*accounts)]
            orders=[pool.submit(match,i) for i in range(traders)]
            queries=[pool.submit(read,i) for i in range(readers)]
            result=[x.result() for x in stops];latencies=[v for x in orders for v in x.result()]
            for q in queries:q.result()
        for i,(t,uid,_) in enumerate(customers):
            assert result[i][1]==result[i+accounts][1]
            impact=result[i][1]['impact']
            assert (impact['orders'],impact['ads'],impact['escrows'])==(resting,1,2)
            f.api('/me',t,want=401)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM orders WHERE state='open' OR reserve<>0").fetchone()==(0,)
            assert db.execute("SELECT COUNT(*) FROM p2p_orders WHERE state='disputed'").fetchone()==(accounts,)
            assert db.execute("SELECT SUM(held) FROM wallets WHERE wallet='merchant_bond' AND asset='USDT'").fetchone()==(accounts*50*10**8,)
            assert db.execute("SELECT SUM(held) FROM wallets WHERE wallet='funding' AND asset='USDT'").fetchone()==(accounts*10*10**8,)
            assert db.execute("SELECT COUNT(*) FROM fills WHERE venue='perp'").fetchone()==(traders*rounds,)
        audit=f.api('/staff/account-protection/audit',e.admin)
        assert (audit['cases'],audit['funds'],audit['mismatches'])==(accounts,2*accounts,0),audit
        support=f.api('/login',data=f.staff['客服坐席'])['token']
        def help_room(i):
            _,_,creds=customers[i]
            body={'email':creds['email'],'body':'请核对本次停用与托管订单',**f.email_proof('protection_help',creds,devices[i])}
            grant=f.api('/auth/protection/help',data=body,device=devices[i])
            f.cmd(support,'claim_ticket',id=grant['ticket'])
            return grant
        with ThreadPoolExecutor(accounts) as pool: rooms=list(pool.map(help_room,range(accounts)))
        help_rounds=8
        e.order(maker,'sell',Decimal('.1')*traders*help_rounds,100)
        second=Barrier(2*accounts+traders)
        def consult(i):
            second.wait()
            receipt=rooms[i]
            for j in range(help_rounds):
                nonce=uuid.uuid4().hex
                def message():
                    return f.api('/auth/protection/help/messages',data={'action':'send','body':'客户核对 '+str(j)},
                                 nonce=nonce,device=devices[i],help_access=receipt['access'])
                assert message()==message()
            f.api('/auth/protection/help/messages',device=devices[i],help_access=receipt['access'])
        def reply(i):
            second.wait()
            for j in range(help_rounds):
                f.cmd(support,'message',id=rooms[i]['ticket'],body='客服核对 '+str(j))
        def other_market(i):
            second.wait()
            for _ in range(help_rounds):assert e.order(takers[i],'buy','.1',100)['state']=='filled'
        with ThreadPoolExecutor(second.parties) as pool:
            work=[pool.submit(consult,i) for i in range(accounts)]+[pool.submit(reply,i) for i in range(accounts)]+[pool.submit(other_market,i) for i in range(traders)]
            for item in work:item.result()
        for room,device in zip(rooms,devices):
            items=f.api('/auth/protection/help/messages',device=device,help_access=room['access'])['items']
            assert len(items)==1+2*help_rounds and sum(x['mine'] for x in items)==1+help_rounds
        f.cli('audit-account-protection');f.cli('audit-c2c');f.cli('audit-support');case.tearDown()
        print(json.dumps(dict(clients=gate.parties,accounts=accounts,retries=accounts,cancelledLimits=accounts*resting,
            protectedEscrows=accounts,heldBondUSDT=accounts*50,heldEscrowUSDT=accounts*10,independentFills=traders*rounds,
            reads=readers*rounds,helpRooms=accounts,helpMessages=2*accounts*help_rounds,helpRetries=accounts*help_rounds,concurrentHelpFills=traders*help_rounds,disable=stats([v for v,_ in result]),order=stats(latencies),differences=0)))


if __name__=='__main__':main()
