"""Upgrade a live two-sided margin book and a separate, previously funded sandbox."""
from pathlib import Path
from unittest.mock import patch
import os
import argparse
import uuid


def run(previous,current):
    os.environ['EXCHANGE_TEST_SERVER']=str(current)
    import fixture
    from test_margin_exit import Exits, BASE
    from test_ledger_recovery import command
    from test_platform import PlatformCase

    case=Exits()
    try:
        with patch.object(fixture,'BIN',previous):
            case.setUp()
            f=case.f
            case.long()
            case.fees()
            case.bids()
            pending=case.order(case.owner,'sell','.01',2100,wallet='margin:ETH')['id']
            ticket=f.cmd(case.owner,'ticket',receipt=dict(type='order',id=pending),body='核对未成交的逐仓委托')['id']
            path='/tickets/'+ticket+'/messages'
            before=f.api(path,case.owner)['caseReceipt']
            history=f.api('/margin/history?symbol=ETH',case.owner)
            wallets=case.me(case.owner)['wallets']
            f.stop()
        assert command(f,'audit-wallets')['marginExits']==0
        f.start()
        assert case.me(case.owner)['wallets']==wallets
        assert f.api(path,case.owner)['caseReceipt']==before
        assert f.api('/margin/history?symbol=ETH',case.owner)==history
        assert not f.api(BASE,case.owner)['items']
        case.quote(want=422)
        f.cmd(case.owner,'cancel_order',id=pending)
        q=case.quote(mode='close',settle='USDT',sweep=True)
        key=uuid.uuid4().hex
        r=case.post(q,key)
        assert r['trade']['fills']==2 and r['trade']['cash']=='299.78'
        new=f.cmd(case.owner,'ticket',receipt=dict(type='margin_exit',id=r['id']),body='核对逐仓还款凭证')['id']
        f.stop()
        f.start()
        assert case.post(q,key)==r
        assert f.api(path,case.owner)['caseReceipt']['initial']==before['initial']
        assert f.api('/tickets/'+new+'/messages',case.owner)['caseReceipt']['current']['id']==r['id']
        assert case.principal('ETH')==0
        case.audit()
        case.tearDown()
    finally:
        case.doCleanups()

    case=PlatformCase()
    case.sandbox=True
    try:
        with patch.object(fixture,'BIN',previous):
            f=fixture.Instance(sandbox=True).__enter__()
            case.addCleanup(f.__exit__,None,None,None)
            case.f=f
            a,_,_=case.user('exit-upgrade')
            f.cmd(a,'sandbox_fund')
            case.move(a,'margin:BTC',100)
            amounts=case.me(a)['wallets']
            f.stop()
        assert command(f,'audit-wallets')['sandboxAssetClaims']==0
        f.start()
        data=case.me(a)
        assert data['wallets']==amounts and data['sandbox']['claimed'] and not data['sandbox']['trading']['claimed']
        assert f.cmd(a,'sandbox_trade_assets')['claimed']
        f.stop()
        f.start()
        assert case.me(a)['sandbox']['trading']['claimed']
        assert case.wallet(a)==900 and case.wallet(a,'margin:BTC')==100
        case.tearDown()
        f.cli('audit-wallets')
        print('Previous ETH debt, order, margin balances, support proof and device preserved. Isolated cash grants unchanged after upgrade and restart.')
    finally:
        case.doCleanups()


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('previous',type=Path)
    p.add_argument('current',type=Path)
    args=p.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
