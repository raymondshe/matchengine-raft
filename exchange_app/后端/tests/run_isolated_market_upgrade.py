"""Upgrade an ETH-only installation with debt and a live OTOCO, then settle the original lots."""
import json
import sqlite3
import sys
from contextlib import closing
from pathlib import Path

import fixture
from test_margin_conditions import CreditCase
from test_spot_conditions import leg

TABLES = ('orders','fills','spot_plans','spot_order_lists','spot_list_versions','spot_list_margin_terms',
          'spot_list_requests','spot_margin_plans','spot_margin_legs','spot_margin_events','spot_margin_allocations',
          'loans','margin_loan_events','wallets','movements','commands')


def snapshot(path):
    with closing(sqlite3.connect(path.as_uri()+'?mode=ro',uri=True)) as db:
        assert db.execute('PRAGMA foreign_key_check').fetchall() == []
        return {t: sorted(db.execute('SELECT * FROM '+t).fetchall(),key=repr) for t in TABLES}


def main(previous):
    candidate = fixture.BIN
    case = CreditCase()
    try:
        fixture.BIN = previous
        case.setUp()
        f=case.f
        case.collateral(cash=450,eth=0)
        case.loan('USDT',30)
        listing = dict(venue='spot',wallet='margin',symbol='ETH',type='limit',side='buy',quantity='.05',price='1950',
                       followUp=dict(sizing='fixed',quantity='.15',takeProfit=leg('maker',2050),stopLoss=leg('limit',1890,1900),
                                     sideEffectType='AUTO_BORROW_REPAY',maxBorrow='.12'))
        active=f.cmd(case.a,'spot_order_list',**listing)['id']
        case.order(case.m,'sell','.05',1950)
        waiting=f.cmd(case.a,'spot_order_list',**listing)['id']
        row=lambda oid:f.api('/spot/order-lists?id='+oid,case.a)['items'][0]
        assert row(active)['state']=='armed' and row(waiting)['state']=='waiting'
        with closing(sqlite3.connect(f.db)) as db:
            assert "margin:ETH" in db.execute("SELECT sql FROM sqlite_schema WHERE name='spot_order_lists'").fetchone()[0]
        f.stop()
        before=snapshot(f.db)
        assert len(before['spot_list_versions'])==1 and len(before['spot_list_margin_terms'])==2 and len(before['loans'])>=2
        fixture.BIN=candidate
        f.start()
        assert before==snapshot(f.db)
        old=row(active)
        assert old['state']=='armed'
        assert f.api('/margin/reconciliation',case.admin)['mismatches']==0
        case.credit(case.a,50)
        case.move(case.a,'margin:SOL',50)
        f.cmd(case.a,'borrow',symbol='SOL',quantity='20')
        f.cmd(case.a,'cancel_spot_list',id=active,expected=old['state'],expectedPlan=old['plan'])
        case.order(case.m,'sell','.05',1950)
        child=row(waiting)
        assert child['state']=='armed'
        f.cmd(case.a,'cancel_spot_list',id=waiting,expected=child['state'],expectedPlan=child['plan'])
        for symbol in ('ETH','SOL'):
            f.cmd(case.a,'repay',symbol=symbol,asset='USDT',repayAll=True)
        case.audit()
        f.cli('audit-isolated-margin')
        f.cli('audit-spot-lists')
        case.tearDown()
        print(json.dumps({'tablesCompared':len(TABLES),'activatedBeforeUpgrade':1,'activatedAfterUpgrade':1,'ledgerDifferences':0}))
    finally:
        case.doCleanups()
        fixture.BIN=candidate

if __name__=='__main__':
    main(Path(sys.argv[1]).resolve())
