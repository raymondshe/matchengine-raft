"""Check real pre-XLAN history, mixed binaries, and encrypted recovery using throwaway accounts."""
import argparse
import os
import sqlite3
from contextlib import closing
from pathlib import Path
from unittest.mock import patch


def run(previous,current):
    os.environ['EXCHANGE_TEST_SERVER']=str(current)
    import fixture
    from test_c2c_incoming import second_service
    from test_xlan import PlatformCredits
    from run_ledger_recovery import handoff,keys
    from test_ledger_recovery import command
    case=PlatformCredits()
    try:
        with patch.object(fixture,'BIN',previous):
            case.setUp()
            f=case.f
            case.spot()
            order=case.order(case.s,'sell','.4',2000)['id']
            case.order(case.b,'buy','.1',2000)
            ticket=f.cmd(case.s,'ticket',receipt=dict(type='order',id=order),body='升级前的部分成交')['id']
            before=f.api('/tickets/'+ticket+'/messages',case.s)['caseReceipt']['initial']
            f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            assert not db.execute("SELECT 1 FROM sqlite_schema WHERE name='xlan_settlements'").fetchone()
        assert command(f,'audit-trade-fees')['mismatches']==0
        assert command(f,'audit-wallets')['mismatches']==0
        f.start()
        assert case.page(case.s)['items']==[]
        assert f.api('/tickets/'+ticket+'/messages',case.s)['caseReceipt']['initial']==before
        case.choose(case.s,'auto')
        # Older writers cannot finalize a fill that owes a platform credit.
        with patch.object(fixture,'BIN',previous),second_service(f) as old:
            old.cmd(case.b,'order',side='buy',quantity='.1',price='2000',symbol='ETH',venue='spot',type='limit',want=500)
        assert case.page(case.s)['items']==[]
        assert case.sql('SELECT COUNT(*) FROM fills')==[(1,)]
        case.order(case.b,'buy','.1',2000)
        record=case.page(case.s)['items'][0]
        assert record['delta']=='0.005'
        f.cmd(case.s,'ticket',receipt=dict(type='xlan',id=record['id']),body='升级后核对星澜币')
        assert case.audit()['entries']==1
        recovery=keys(f)
        f.stop()
        handoff(f,*recovery)
        assert case.page(case.s)['items']==[record]
        case.order(case.b,'buy','.1',2000)
        assert case.page(case.s)['items'][0]['refund']=='0.005'
        assert case.audit()['entries']==2
        case.tearDown()
        print('Pre-upgrade fill preserved. Legacy write refused. Encrypted handoff retained preference, support proofs and exact rebate.')
    finally:
        case.doCleanups()


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous',type=Path)
    parser.add_argument('current',type=Path)
    args=parser.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
