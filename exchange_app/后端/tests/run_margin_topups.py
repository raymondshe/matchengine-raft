"""Confirmed EVM funds, two-sided automatic collateral transfer and a signed restore across upgrade."""
import json
import sqlite3
import sys
import uuid
from argparse import ArgumentParser
from contextlib import ExitStack,closing
from decimal import Decimal
from pathlib import Path
import fixture
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def funded_long(e, *, base_in_spot=True):
    f,c=e.f,e.case
    trader,uid,creds=c.user('逐仓补仓联调')
    address=e.deposit(trader,500)
    tx=e.node.send_asset('ETH',address,'1.4')
    e.node.finalize();f.verify(trader,'ERC20',tx)
    assert c.wallet(trader,'funding','ETH')==Decimal('1.4')
    e.deposit(e.admin,1300); f.cmd(e.admin,'fund_pool',asset='USDT',quantity='1300')
    c.move(trader,'margin:ETH',1,'ETH')
    f.cmd(trader,'borrow',symbol='ETH',asset='USDT',quantity='1000')
    c.move(trader,'funding','1000',source='margin:ETH')
    transfer=c.move(trader,'spot',100)['id']
    if base_in_spot:c.move(trader,'spot','.3','ETH')
    return trader,uid,creds,transfer


def records(path):
    with closing(sqlite3.connect(path.as_uri()+'?mode=ro',uri=True)) as db:
        assert not db.execute('PRAGMA foreign_key_check').fetchall()
        names=('wallets','movements','loans','margin_loan_events','orders','support_cases','tickets','messages','commands','deposits')
        return {t:sorted(db.execute('SELECT '+('rowid,*' if t=='support_cases' else '*')+' FROM '+t).fetchall(),key=repr) for t in names}


def main(previous):
    current=fixture.BIN
    try:
        if previous:fixture.BIN=previous
        with ExitStack() as stack:
            e=FundedExchange(stack)
            f,c=e.f,e.case
            trader,uid,_,original=funded_long(e,base_in_spot=False)
            ticket=f.cmd(trader,'ticket',receipt={'type':'transfer','id':original},body='核对原划转')['id']
            admin=e.admin
            if previous:
                before=records(f.db)
                f.stop();fixture.BIN=current;f.start()
                assert records(f.db)==before
            assert f.api('/tickets/'+ticket+'/messages',admin)['caseReceipt']['current']['amount']=='100'
            assert not c.me(trader)['marginAccounts']['ETH']['autoTopUp']['enabled']
            f.prices['ETH']=1200
            c.wait_for(lambda:c.me(trader)['marginAccounts']['ETH']['risk']['atCall'])
            assert c.wallet(trader,'spot')==100 and f.api('/margin/topups?symbol=ETH',trader)['items']==[]
            with second_service(f) as other:
                terms=dict(symbol='ETH',ruleRevision='1',expectedRevision='0',enabled=True,nonce=uuid.uuid4().hex)
                assert f.cmd(trader,'margin_auto_topup',**terms)==other.cmd(trader,'margin_auto_topup',**terms)
                history=lambda:f.api('/margin/topups?symbol=ETH',trader)['items']
                c.wait_for(lambda:len(history())==1)
                assert history()[0]['status']=='insufficient' and c.wallet(trader,'spot')==100
                c.move(trader,'spot','.3','ETH')
                c.wait_for(lambda:len(history())==2)
            paid=history()[0];assert paid['quotePaid']=='100' and Decimal('.1666')<Decimal(paid['basePaid'])<Decimal('.167')
            assert c.wallet(trader,'spot','ETH')==Decimal('.3')-Decimal(paid['basePaid'])
            assert c.wallet(trader,'margin:ETH','ETH')==1+Decimal(paid['basePaid'])
            key={'type':'margin_topup','id':paid['id']}
            case=f.cmd(trader,'ticket',receipt=key,body='核对两币自动补仓')['id']
            assert f.api('/tickets/'+case+'/messages',admin)['caseReceipt']['initial']['topUp']==paid
            policy=f.cmd(trader,'margin_auto_topup',symbol='ETH',enabled=False,expectedRevision='1',ruleRevision='1')
            assert not policy['topUpPolicy']['enabled']
            r=f.api('/margin/topups/audit',admin)
            assert (r['applied'],r['insufficient'],r['policies'],r['mismatches'])==(1,1,2,0)
            secret=f.path/'restore-key';recipient=command(f,'ledger-recovery-key',secret)['recipient']
            authority=command(f,'ledger-backup-authority')['authority']
            command(f,'backup-ledger',recipient,f.path/'saved')
            command(f,'restore-ledger',f.path/'saved',authority,secret,f.path/'review')
            copy=f.path/'review/exchange.sqlite3'
            assert r==command(f,'audit-margin-topups',db=copy) and records(f.db)==records(copy)
            with closing(sqlite3.connect(copy.as_uri()+'?mode=ro',uri=True)) as db:
                assert db.execute("SELECT count(*) FROM sqlite_schema WHERE name GLOB 'ledger_write_guard_*' AND tbl_name IN('margin_topups','margin_topup_policies','margin_topup_debt_checks')").fetchone()==(9,)
            f.cli('audit-wallets');f.cli('audit-support');f.cli('audit-isolated-margin');c.tearDown()
            print(json.dumps({'confirmedETH':'1.4','confirmedUSDT':'1800','quoteTransferred':paid['quotePaid'],'baseTransferred':paid['basePaid'],'afterRatio':paid['afterRatio'],'shortfalls':1,'supportReceipt':True,'encryptedRestore':True,'migrated':bool(previous),'mismatches':0}))
    finally:fixture.BIN=current

if __name__=='__main__':
    args=ArgumentParser();args.add_argument('--upgrade-from',type=Path)
    main(args.parse_args().upgrade_from)
