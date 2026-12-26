"""Private C2C purchase -> old partial bid -> grid -> signed restoration -> local ETH payout."""
from contextlib import ExitStack, closing
from decimal import Decimal as D
from pathlib import Path
from unittest.mock import patch
import argparse
import os
import sqlite3
import uuid

def run(previous,current):
    os.environ['EXCHANGE_TEST_SERVER']=str(current)
    import fixture
    from run_evm_withdrawals import PayoutLab
    from run_spot_order_lists import buy_from_merchant, fund_from_chain, withdraw_remainder
    from run_ledger_recovery import keys,handoff
    from test_c2c_express import ExpressCase
    from test_grid import ROOT,spec,accept
    from test_email_security import new_device
    with ExitStack() as stack:
        with patch.object(fixture,'BIN',previous):
            case=ExpressCase()
            case.setUp()
            stack.callback(case.doCleanups)
            f=case.f
            lab=PayoutLab(f)
            stack.callback(lab.close)
            merchant,mid,_=case.user('grid-shop')
            a,uid,cred=case.user('grid-owner')
            b,_,_=case.user('grid-maker')
            fund_from_chain(case,lab.eth,merchant,'USDT',1000)
            fund_from_chain(case,lab.eth,b,'ETH',1)
            buy_from_merchant(case,merchant,mid,a)
            case.move(a,'spot',300)
            case.move(b,'spot',1,'ETH')
            original=case.order(a,'buy','.03',1700)['id']
            case.order(b,'sell','.02',1700)
            assert case.wallet(a,'spot')==249 and case.wallet(a,'spot',field='held')==17
            old=f.cmd(a,'ticket',receipt=dict(type='order',id=original),body='核对该笔买单')['id']
            path='/tickets/'+old+'/messages'
            proof=f.api(path,a)['caseReceipt']['initial']
            money=case.me(a)['wallets']
            f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT count(*) FROM sqlite_schema WHERE name='spot_grids'").fetchone()==(0,)
        f.start()
        assert case.me(a)['wallets']==money and f.api(path,a)['caseReceipt']['initial']==proof
        assert f.api(ROOT,a)['items']==[]
        f.api(ROOT+'/preview',a,spec(seconds=30),want=422)
        q=f.api(ROOT+'/preview',a,spec())
        key=uuid.uuid4().hex
        result=f.api('/command',a,accept(q),key)
        i=result['id']
        def detail():return f.api(ROOT+'/events?id='+i,a)['plan']
        case.order(b,'sell','.004',1900)
        part=detail()
        assert part['heads'][1]['remaining']=='0.006' and part['heldQuote']=='29.4'
        ticket=f.cmd(a,'ticket',receipt=dict(type='spot_grid',id=i),body='网格成交核对')['id']
        linked='/tickets/'+ticket+'/messages'
        secure=keys(f)
        f.stop()
        handoff(f,*secure)
        assert detail()==part and f.api('/command',a,accept(q),key)==result
        assert f.api(path,a)['caseReceipt']['initial']==proof
        assert f.api(linked,a)['caseReceipt']['current']['open']==4
        print('C2C 300 USDT, original ETH bid, 4 live grid legs, one partial fill and support restored.',flush=True)
        case.order(b,'sell','.006',1900)
        case.wait_for(lambda:detail()['orders']==5)
        case.order(b,'buy','.01',2000)
        case.wait_for(lambda:detail()['orders']==6)
        assert detail()['totals']['paired']['quote']=='1'
        assert f.cmd(a,'grid_stop',id=i)['count']==4
        assert f.api(linked,a)['caseReceipt']['current']['completed']==1
        assert case.wallet(a,'spot',field='held')==17
        f.cmd(a,'cancel_order',id=original)
        assert case.wallet(a,'spot')==267 and case.wallet(a,'spot','ETH')==D('.02')
        withdraw_remainder(case,lab,a)
        assert case.wallet(a,'spot','ETH')==0
        stale=f.api(ROOT+'/preview',a,spec(lower='1500',upper='1900'))
        marker=f.device
        nxt=new_device()
        login=f.api('/login',data={**cred,**f.email_proof('device',cred,nxt)},device=nxt)
        f.api(ROOT,a,want=401)
        f.device=nxt
        a=login['token']
        f.api('/command',a,accept(stale),uuid.uuid4().hex,want=422)
        assert detail()['state']=='stopped'
        f.device=marker
        report=f.api('/staff/ledger/audit',case.admin)
        assert (report['spotGrids'],report['gridOrders'],report['mismatches'])==(1,6,0)
        for cmd in ['audit-wallets','audit-support','audit-spot-settlements','audit-trade-fees','audit-order-limits','audit-c2c','audit-withdrawals']:
            f.cli(cmd)
        print('Restored: 1 paired round, 267 USDT, 0.019 ETH delivered privately. Old session and stale preview rejected.')

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous',type=Path)
    parser.add_argument('current',type=Path)
    args=parser.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
