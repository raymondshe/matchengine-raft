"""Migrate genuine prior-version fills, fees, margin holds and an open helpdesk ticket."""
from contextlib import ExitStack,closing
from decimal import Decimal as D
from pathlib import Path
from unittest.mock import patch
import argparse
import os
import sqlite3
from urllib.parse import urlencode


def run(previous,current):
    os.environ['EXCHANGE_TEST_SERVER']=str(current)
    import fixture
    from run_insurance_settlements import FundedExchange
    from run_ledger_recovery import keys,handoff
    with ExitStack() as stack:
        with patch.object(fixture,'BIN',previous):
            e=FundedExchange(stack)
            case,f=e.case,e.f
            a,uid,_=e.trader('report-long',200)
            b,_,_=e.trader('report-short',200)
            f.cmd(e.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=200,takerPpm=500,expected='0')
            risk='/positions/risk?symbol=SOLUSDT'
            case.wait_for(lambda:(f.api('/market?venue=perp&symbol=SOL')['mark'] or {}).get('fresh'))
            e.order(a,'buy',2,100)
            e.order(b,'sell',2,100)
            lot=f.api(risk,a)['selected']['id']
            args=dict(venue='perp',sym='SOL',leverage=10,contract=lot,intent='close')
            case.order(b,'buy',1,103,**args)
            old=case.order(a,'sell',1,103,**args)
            receipt=dict(type='order',id=old['id'])
            original=f.cmd(a,'ticket',receipt=receipt,body='请核对旧版的部分平仓')['id']
            link='/tickets/'+original+'/messages'
            card=f.api(link,a)['caseReceipt']['initial']
            wallets=case.me(a)['wallets']
            f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            sql="SELECT * FROM movements WHERE wallet='futures' ORDER BY seq"
            posts=db.execute(sql).fetchall()
            assert not db.execute("SELECT 1 FROM sqlite_schema WHERE name='futures_pnl_days'").fetchone()
            assert 'futures_income' not in db.execute("SELECT sql FROM sqlite_schema WHERE name='support_cases'").fetchone()[0]
        f.start()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(sql).fetchall()==posts
            assert db.execute("SELECT 1 FROM sqlite_schema WHERE name='futures_pnl_days'").fetchone()
        assert case.me(a)['wallets']==wallets
        assert f.api(link,a)['caseReceipt']['initial']==card
        assert f.cmd(a,'ticket',receipt=receipt,body='仍在处理')['id']==original
        report='/positions/pnl?period=7d'
        r=f.api(report,a)
        t=r['totals']
        assert (t['netTransfer'],t['settled'],t['commission'],t['pnl'],t['closing'])==('200','3','0.0915','2.9085','202.9085')
        assert D(t['held'])==case.wallet(a,'futures',field='held')==10
        page='/positions/pnl/entries?'+urlencode(dict(asset='USDT',day=r['end'],zone=r['zone'],snapshot=r['days'][-1]['snapshot'],category='settlement'))
        records=f.api(page,a)['items']
        assert len(records)==1 and records[0]['order']==old['id']
        ref=dict(type='futures_income',id=records[0]['seq'])
        ticket=f.cmd(a,'ticket',receipt=ref,body='咨询迁移前的盈利记录')['id']
        path='/tickets/'+ticket+'/messages'
        current_card=f.api(path,a)['caseReceipt']['initial']
        secure=keys(f)
        f.stop()
        handoff(f,*secure)
        assert f.api(report,a)['totals']==t
        assert f.api(page,a)['items']==records
        assert f.api(link,a)['caseReceipt']['initial']==card
        assert f.api(path,a)['caseReceipt']['current']==current_card
        case.wait_for(lambda:(f.api('/market?venue=perp&symbol=SOL')['mark'] or {}).get('fresh'))
        case.order(b,'buy',1,98,**args)
        case.order(a,'sell',1,98,**args)
        settled=f.api(report,a)['totals']
        assert (settled['held'],settled['settled'],settled['commission'],settled['pnl'])==('0','1','0.1405','0.8595')
        assert D(settled['closing'])==case.wallet(a,'futures')==D('200.8595')
        assert f.api(page,a)['items']==records
        assert f.api(report+'&scope=platform&uid='+uid,e.admin)['totals']==settled
        for cmd in ['audit-wallets','audit-perp-closes','audit-trade-fees','audit-support']:f.cli(cmd)
        case.tearDown()
        print('Partial close, existing position, old and new tickets, historical page, signed handoff, 2nd close and 200.8595 USDT checked.')


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous',type=Path)
    parser.add_argument('current',type=Path)
    args=parser.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
