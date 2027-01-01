"""Upgrade with existing collateral and a partially matched order, then fence and restore a live TWAP plan."""
from contextlib import ExitStack,closing
from pathlib import Path
from unittest.mock import patch
from decimal import Decimal as D
import argparse
import sqlite3
import os
import time
import uuid

def run(previous,current):
    os.environ['EXCHANGE_TEST_SERVER']=str(current)
    import fixture
    from run_insurance_settlements import FundedExchange
    from run_ledger_recovery import keys,handoff
    from test_twap import accept,instruction,ROOT
    from test_email_security import new_device
    with ExitStack() as stack:
        with patch.object(fixture,'BIN',previous):
            e=FundedExchange(stack)
            case,f=e.case,e.f
            a,uid,credentials=e.trader('before-twap',900)
            b,_,_=e.trader('counter',900)
            case.wait_for(lambda:(f.api('/market?venue=perp&symbol=SOL')['mark'] or {}).get('fresh'))
            order=e.order(b,'sell',6,100)['id']
            e.order(a,'buy',1,100)
            old=f.cmd(a,'ticket',receipt=dict(type='order',id=f.api('/me',a)['orders'][0]['id']),body='核对成交')['id']
            path='/tickets/'+old+'/messages'
            initial=f.api(path,a)['caseReceipt']['initial']
            held=case.wallet(a,'futures',field='held')
            assert held==10
            money=case.me(a)['wallets']
            f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM sqlite_schema WHERE name='twap_plans'").fetchone()==(0,)
            assert "'twap'" not in db.execute("SELECT sql FROM sqlite_schema WHERE name='support_cases'").fetchone()[0]
        f.start()
        assert case.me(a)['wallets']==money and f.api(path,a)['caseReceipt']['initial']==initial
        assert f.api('/orders/receipt?order='+order,b)['detail']['remaining']=='5'
        assert f.api(ROOT,a)['items']==[]
        def review(**kw):
            return f.api(ROOT+'/preview',a,instruction(market='futures',symbol='SOL',quantity='5',price='100',leverage=10,**kw))
        def submit(q,key=None,want=200):return f.api('/command',a,accept(q),key or uuid.uuid4().hex,want=want)
        def info(i):return f.api(ROOT+'/events?id='+i,a)
        def view(i):return info(i)['plan']
        f.api(ROOT+'/preview',a,instruction(market='futures',symbol='SOL',quantity='5',price='100',leverage=10),want=422)
        print('Old 1 SOL fill, 5 pending, wallet and support survived upgrade. Normal minimum duration enforced.',flush=True)
        stale=review(parts=5,interval=60)
        op=uuid.uuid4().hex
        normal=review(parts=5,interval=60)
        r=submit(normal,op)
        i=r['id']
        case.wait_for(lambda:view(i)['filled']=='1')
        pause=f.cmd(a,'twap_control',id=i,action='pause')
        assert pause['state']=='paused'
        current_ticket=f.cmd(a,'ticket',receipt=dict(type='twap',id=i),body='核对进度')['id']
        ticket_path='/tickets/'+current_ticket+'/messages'
        new_card=f.api(ticket_path,a)['caseReceipt']['current']
        prev=f.device
        nxt=new_device()
        login=f.api('/login',data={**credentials,**f.email_proof('device',credentials,nxt)},device=nxt)
        f.api(ROOT,a,want=401)
        f.device=nxt
        a=login['token']
        submit(stale,want=422)
        assert view(i)['state']=='paused'
        first=info(i)['items'][-1]
        secure=keys(f)
        f.stop()
        handoff(f,*secure)
        assert submit(normal,op)==r
        assert info(i)['items'][-1]==first
        assert f.api(ticket_path,a)['caseReceipt']['current']==new_card
        assert f.api(path,a)['caseReceipt']['initial']==initial
        assert case.wallet(a,'futures',field='held')==20
        f.cmd(a,'twap_control',id=i,action='resume',revision=pause['revision'])
        case.wait_for(lambda:view(i)['done']==2,75)
        assert view(i)['filled']=='2'
        f.cmd(a,'twap_control',id=i,action='cancel')
        assert f.api(ticket_path,a)['caseReceipt']['current']['filled']=='2'
        assert case.wallet(a,'futures',field='held')==30
        assert case.wallet(a,'futures')==870
        f.device=prev
        assert f.api('/orders/receipt?order='+order,b)['detail']['remaining']=='3'
        f.cmd(b,'cancel_order',id=order)
        report=f.api('/staff/ledger/audit',e.admin)
        assert (report['twapPlans'],report['twapOrders'],report['mismatches'])==(1,2,0)
        for command in ['audit-wallets','audit-support','audit-perp-closes','audit-order-limits','audit-trade-fees']:f.cli(command)
        case.tearDown()
        print('Signed restore, device change, replay, real 60s schedule, cancellation, 3 SOL locked at 10x and support verified.')

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous',type=Path)
    parser.add_argument('current',type=Path)
    args=parser.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
