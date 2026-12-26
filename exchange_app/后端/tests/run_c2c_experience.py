"""Upgrade a funded C2C book and settle three payment methods across both eligibility-aware and previous Rust writers."""
import argparse
import json
import sqlite3
import uuid
from contextlib import ExitStack, closing
from pathlib import Path

import fixture
from run_c2c_blocks import merchant
from run_insurance_settlements import FundedExchange
from test_c2c_ads import AdHelpers
from test_c2c_experience import FIRST, VETERAN, advertise, ids, market, settle
from test_c2c_incoming import second_service
from test_c2c_offers import authorize, take
from test_ledger_recovery import command


def run(previous):
    target=fixture.BIN
    with ExitStack() as stack:
        stack.callback(setattr,fixture,'BIN',target)
        if previous:fixture.BIN=previous
        e=FundedExchange(stack); f=e.f
        case=AdHelpers();case.f=f;case.admin=e.admin
        m,mid,neutral,custody,_=merchant(e,case,'成交条件商家','8')
        veteran,vid,_=case.user('历史买方')
        new,nid,_=case.user('下一笔放币')
        old=f.cmd(veteran,'p2p_order',ad=neutral,quantity='2',channel='bank')['id']
        settle(f,veteran,m,old)
        pending=f.cmd(new,'p2p_order',ad=neutral,quantity='2',channel='alipay')['id']
        f.cmd(new,'p2p_step',id=pending,step='paid',payerReference='LOCAL-HISTORICAL-ALIPAY')
        if previous:
            with closing(sqlite3.connect(f.db)) as db:
                assert not db.execute("SELECT 1 FROM sqlite_schema WHERE name='c2c_experience'").fetchone()
            f.stop();fixture.BIN=target;f.start()
            with closing(sqlite3.connect(f.db)) as db:
                assert dict(db.execute('SELECT uid,completed FROM c2c_experience WHERE event=0'))=={mid:1,vid:1}
        first=advertise(f,m,FIRST,price='6.80',quantity='4',maximum='2')['id']
        qualified=advertise(f,m,VETERAN,price='6.90',quantity='4',maximum='2')['id']
        buy_ad=advertise(f,m,VETERAN,side='buy',price='7')['id']
        assert ids(market(f,new,beginner=1))==[first]
        assert [market(f,t,personal=1)['completedOrders'] for t in (m,veteran,new)]==['1','1','0']
        with second_service(f) as peer:
            q=authorize(f,new,first,price='6.80',channel='wechat')
            stale=case.preview(new,'1',rail='bank')
            booked=take(peer,new,q)['id']
            f.release(m,pending)
            case.place(new,stale,want=409)
            fresh=authorize(peer,new,qualified,price='6.90',channel='alipay')
            qualified_order=take(f,new,fresh)['id']
            settle(f,new,m,booked); settle(f,new,m,qualified_order)
            assert case.read(new,booked)['experienceAtOrder']==dict(limits=FIRST,eligible=True,completed='0')
            assert case.read(new,qualified_order)['experienceAtOrder']==dict(limits=VETERAN,eligible=True,completed='1')
            q=authorize(peer,veteran,buy_ad,side='sell',amount='1',channel='bank',payment='LOCAL-BANK-RECEIVING')
            sale=take(f,veteran,q,payment='LOCAL-BANK-RECEIVING')['id']
            settle(f,m,veteran,sale)
        if previous:
            fixture.BIN=previous
            try:
                with second_service(f) as legacy:
                    old_quote=authorize(legacy,veteran,first,price='6.80',amount='1')
                    nonce=uuid.uuid4().hex
                    take(legacy,veteran,old_quote,nonce=nonce,want=(409,422,500))
                    with closing(sqlite3.connect(f.db)) as db:
                        assert not db.execute('SELECT 1 FROM commands WHERE uid=? AND nonce=?',(vid,nonce)).fetchone()
                        assert db.execute('SELECT count(*) FROM p2p_orders').fetchone()==(5,)
                    a=case.terms(m,first)
                    edited=legacy.cmd(m,'ad_manage',action='edit',id=a['id'],revision=a['revision'],expectedQuantity=a['quantity'],
                                      quantity=a['quantity'],minimum=a['minimum'],maximum=a['maximum'],price='6.75')
                    assert case.terms(m,edited['id'])['orderLimits']==FIRST
                    authorize(f,veteran,edited['id'],price='6.75',amount='1',want=409)
            finally:fixture.BIN=target
        assert case.wallet(new)==6 and case.wallet(veteran)==1
        assert case.wallet(m,'merchant_bond',field='held')==100 and e.node.token_balance(custody)==155*10**6
        assert [market(f,t,personal=1)['completedOrders'] for t in (m,veteran,new)]==['5','2','3']
        summary=case.audit()['summary']
        assert (summary['experienceOrders'],summary['mismatches'])==(3,0),summary
        key=f.path/'storage.key';recipient=command(f,'ledger-recovery-key',key)['recipient']
        authority=command(f,'ledger-backup-authority')['authority']
        command(f,'backup-ledger',recipient,f.path/'signed')
        command(f,'restore-ledger',f.path/'signed',authority,key,f.path/'recovered')
        recovered=f.path/'recovered/exchange.sqlite3'
        assert command(f,'audit-c2c',db=recovered)['summary']['mismatches']==0
        with closing(sqlite3.connect(f.db)) as live, closing(sqlite3.connect(recovered)) as copy:
            for table in ['c2c_experience_epoch','c2c_experience','c2c_ad_limits','c2c_order_eligibility','p2p_orders','movements','wallets']:
                sql='SELECT * FROM '+table+' ORDER BY 1,2'
                assert live.execute(sql).fetchall()==copy.execute(sql).fetchall(),table
        f.cli('audit-wallets');case.tearDown()
        print(json.dumps(dict(fundedUSDT=155,merchantBondUSDT=100,rails=3,released=5,qualifiedOrders=3,
                              cumulative=[5,2,3],historicalBaseline=bool(previous),oldWriterGuarded=bool(previous),
                              signedRestore=True,mismatches=0)))

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--upgrade-from',type=Path)
    run(parser.parse_args().upgrade_from)
