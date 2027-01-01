"""Preserve legacy list terms, coexisting matchers, and an OPO hold across a signed ledger handoff."""
import argparse
import os
import sqlite3
import subprocess
import uuid
from contextlib import closing
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch


def run(previous,current):
    os.environ['EXCHANGE_TEST_SERVER']=str(current)
    import fixture
    from run_ledger_recovery import handoff,keys
    from test_spot_order_lists import ListFixture,pending
    from test_c2c_incoming import second_service
    from test_ledger_recovery import command
    case=ListFixture()
    try:
        with patch.object(fixture,'BIN',previous):
            case.setUp()
            f=case.f
            legacy=case.submit()['id']
            case.order(case.b,'sell','.04',2000)
            assert case.wallet(case.a,'spot','ETH')==Decimal('.04')
            with closing(sqlite3.connect(f.db)) as db:
                assert not db.execute("SELECT 1 FROM sqlite_schema WHERE name='spot_list_proceeds'").fetchone()
            f.stop()
        f.start()
        assert case.item(legacy)['sizing']=='net' and 'proceeds' not in case.item(legacy)
        case.move(case.a,'funding','.04','ETH','spot')
        case.order(case.b,'sell','.06',2000)
        assert case.item(legacy)['state']=='rejected'
        body=case.body(pending('proceeds'))
        nonce=uuid.uuid4().hex
        ack=case.submit(body,nonce)
        order=ack['id']
        with patch.object(fixture,'BIN',previous), second_service(f) as old:
            old.api('/command',case.a,body,uuid.uuid4().hex,want=422)
            old.cmd(case.b,'order',side='sell',quantity='.04',price='2000',symbol='ETH',venue='spot',type='limit')
            assert case.item(order)['proceeds']['held']=='0.04'
            assert case.wallet(case.a,'spot','ETH')==Decimal('.06')
            outdated=old.api('/orders/cancel-all/quote',case.a,dict(wallet='spot',symbol='ETH',side='buy',category='orders'))
            old.cmd(case.a,'cancel_all_orders',authorization=outdated['authorization'],want=(422,500))
            assert case.item(order)['proceeds']['held']=='0.04'
            last=dict(kind='order',side='sell',quantity='.06',price='2000',symbol='ETH',venue='spot',type='limit')
            retry=uuid.uuid4().hex
            old.api('/command',case.b,last,retry,want=500)
            assert case.item(order)['working']['filled']=='0.04'
            assert case.wallet(case.a,'spot','ETH','held')==Decimal('.04')
        key,recipient,pin=keys(f)
        # A still-valid wallet cannot make missing collateral records safe to recreate.
        for label,missing,expected in (
            ('partial',('spot_proceeds_due',),'所得凭证结构不完整'),
            ('all',('spot_proceeds_cancel_due','spot_proceeds_cancel_reports','spot_proceeds_due','spot_proceeds_fills','spot_list_proceeds'),'缺少成交所得凭证'),
        ):
            clone=f.path/(label+'-damaged.sqlite3')
            with closing(sqlite3.connect(f.db)) as source,closing(sqlite3.connect(clone)) as target:
                source.backup(target)
                for table in missing:target.execute("DROP TABLE "+table)
                target.commit()
            probe=subprocess.run([current,'serve'],env={**f.env,'EXCHANGE_DB':str(clone),'EXCHANGE_BIND':'127.0.0.1:0'},
                                 capture_output=True,text=True,timeout=12)
            assert probe.returncode and expected in probe.stderr,(label,probe.stderr[-320:])
        f.stop()
        handoff(f,key,recipient,pin)
        assert case.item(order)['proceeds']['held']=='0.04' and case.submit(body,nonce)==ack
        result=f.api('/command',case.b,last,retry)
        assert result['filled']=='0.06' and f.api('/command',case.b,last,retry)==result
        funded=case.item(order)['proceeds']
        assert (funded['assigned'],funded['held'],funded['returned'])==('0.1','0','0')
        case.order(case.c,'buy','.11',1890)
        case.order(case.b,'sell','.01',1890)
        assert case.item(order)['child']['filled']=='0.1'
        for audit in ('audit-spot-lists','audit-trade-fees','audit-wallets','audit-spot-settlements'):
            assert command(f,audit)['mismatches']==0
        print('Pre-upgrade net terms preserved; older matcher locked a partial fill and rolled back final fill. Restored active OPO hold settled exactly once.')
    finally:
        case.doCleanups()


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('previous',type=Path);p.add_argument('current',type=Path)
    args=p.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
