"""Upgrade a live spot-discount ledger and fence writers with superseded prices."""
import argparse
from contextlib import closing
import os
from pathlib import Path
import sqlite3
import socket
import subprocess
import uuid

import fixture
from test_bnb_fees import BnbFees


def run(previous, current):
    original=fixture.BIN
    case=BnbFees()
    # Exercise the independently upgradeable local ledger and its original fee receipts.
    case.legacy_lan=True
    try:
        fixture.BIN=previous
        case.setUp()
        f, customer, maker=case.f,case.b,case.s
        case.bnb(customer)
        case.setting(customer)
        old_order,_=case.match()
        prior=case.detail(customer,old_order)
        prior_paid=prior['items'][0]['commission']
        assert prior_paid['bnbDiscount']['discountPercent']==25
        archive=f.path/'previous.sqlite'
        with closing(sqlite3.connect(f.db.as_uri()+'?mode=ro',uri=True)) as src, closing(sqlite3.connect(archive)) as dst:
            src.backup(dst)
        # Exercise the read-only old schema before normal service migration.
        for audit in ('audit-trade-fees','audit-support'):
            subprocess.run([current,audit],env={**f.env,'EXCHANGE_DB':str(archive)},check=True,stdout=subprocess.DEVNULL)
        with closing(sqlite3.connect(archive.as_uri()+'?mode=ro',uri=True)) as db:
            assert 'futures_enabled' not in [r[1] for r in db.execute('PRAGMA table_info(bnb_fee_preferences)')]
        f.stop();fixture.BIN=current;f.start()
        assert case.detail(customer,old_order)['items'][0]['commission']==prior_paid
        assert not f.api('/fees/bnb',customer)['futures']['enabled']
        case.credit(customer,200);case.move(customer,'futures',200)
        case.credit(maker,200);case.move(maker,'futures',200)
        case.move(customer,'futures','.25','BNB',source='spot')
        f.cmd(case.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=200,takerPpm=500,expected='0')
        f.cmd(customer,'set_perp_bnb_fee',enabled=True,expected='0')
        order=case.order(customer,'buy',1,100,venue='perp',sym='SOL',leverage=10)['id']
        term=dict(kind='order',symbol='SOL',venue='perp',side='sell',type='limit',price='100',quantity='1',leverage=10)
        request_id=uuid.uuid4().hex
        before=case.sql('SELECT count(*) FROM fills')[0][0]
        with socket.socket() as port:
            port.bind(('127.0.0.1',0))
            addr='127.0.0.1:'+str(port.getsockname()[1])
        refused=subprocess.run([previous,'serve-lan'],env={**f.env,'EXCHANGE_BIND':addr},capture_output=True,text=True,timeout=8)
        assert refused.returncode and '账本' in refused.stderr
        settings=f.api('/fees/bnb',customer)
        f.cmd(customer,'set_bnb_fee',enabled=False,expected=settings['revision'])
        assert f.api('/fees/bnb',customer)['futures']['enabled']
        assert case.sql('SELECT count(*) FROM fills')[0][0]==before
        result=f.api('/command',maker,term,request_id)
        assert f.api('/command',maker,term,request_id)==result
        assert case.sql('SELECT count(*) FROM fills')[0][0]==before+1
        assert case.detail(customer,order)['items'][0]['commission']['asset']=='BNB'
        f.cli('audit-trade-fees');f.cli('audit-wallets')
        print('Read-only archive, historical spot receipt, separate elections and old writer fence and idempotent futures settlement reconciled.')
    finally:
        fixture.BIN=current
        case.doCleanups()
        fixture.BIN=original


if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('previous',type=Path)
    parser.add_argument('--current',type=Path,default=Path(__file__).resolve().parents[1]/'target/release/exchange-server')
    args=parser.parse_args()
    run(args.previous.resolve(),args.current.resolve())
