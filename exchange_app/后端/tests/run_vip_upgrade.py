"""Validate pre-VIP history, mixed writers, signed handoff, and subsequent charges."""
import argparse
from pathlib import Path
from unittest.mock import patch
import os


def run(previous,current):
    os.environ['EXCHANGE_TEST_SERVER']=str(current)
    import fixture
    from test_vip import Rewards
    from test_c2c_incoming import second_service
    from run_ledger_recovery import handoff,keys
    from test_ledger_recovery import command
    case=Rewards()
    try:
        with patch.object(fixture,'BIN',previous):
            case.setUp()
            f=case.f
            case.start()
            maker=case.order(case.s,'sell','1',2000)['id']
            case.order(case.b,'buy','.1',2000)
            old=f.api('/fees/xlan',case.b)['items'][0]
            ticket=f.cmd(case.b,'ticket',receipt=dict(type='xlan',id=old['id']),body='VIP 上线前核对奖励')['id']
            original=f.api('/tickets/'+ticket+'/messages',case.b)['caseReceipt']['initial']
            balances=case.me(case.b)['wallets']
            f.stop()
        assert case.sql("SELECT COUNT(*) FROM sqlite_schema WHERE name='vip_entries'")==[(0,)]
        for check in ['audit-wallets','audit-trade-fees']:
            assert command(f,check)['mismatches']==0
        f.start()
        assert case.page()['items']==[] and case.me(case.b)['wallets']==balances
        assert f.api('/tickets/'+ticket+'/messages',case.b)['caseReceipt']['initial']==original
        policy=case.enable()
        assert policy['afterFill']=='1'
        with patch.object(fixture,'BIN',previous),second_service(f) as older:
            older.cmd(case.b,'order',side='buy',type='limit',venue='spot',symbol='ETH',quantity='.5',price='2000',want=500)
        assert case.sql('SELECT remaining FROM orders WHERE id=?',(maker,))==[(90000000,)]
        assert case.page()['summary']['count']=='0'
        case.order(case.b,'buy','.5',2000)
        case.order(case.b,'buy','.1',2000)
        earned=case.page()['items'][0]
        assert earned['amount']=='0.000005'
        tid=f.cmd(case.b,'ticket',receipt=dict(type='vip',id=earned['id']),body='请核对会员返费')['id']
        case.audit(1)
        secured=keys(f)
        f.stop()
        handoff(f,*secured)
        assert case.page()['items'][0]==earned and case.page()['policy']==policy
        assert f.api('/tickets/'+tid+'/messages',case.b)['caseReceipt']['current']['movement']==earned['movement']
        case.order(case.b,'buy','.1',2000)
        assert case.page()['items'][0]['amount']=='0.000005'
        case.audit(2)
        case.tearDown()
        print('Legacy trade, pending maker and support preserved. Old writer refused. First and subsequent VIP rebates verified across signed recovery.')
    finally:
        case.doCleanups()


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous',type=Path)
    parser.add_argument('current',type=Path)
    args=parser.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
