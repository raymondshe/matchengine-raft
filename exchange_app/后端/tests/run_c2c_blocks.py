"""Exercise a real funded order book, both counterparty choices, protected settlement and signed recovery."""
import argparse
import json
import sqlite3
import uuid
from contextlib import closing, ExitStack
from pathlib import Path
import fixture
from run_insurance_settlements import FundedExchange
from test_c2c_ads import AdHelpers
from test_c2c_blocks import restriction
from test_c2c_incoming import second_service
from test_c2c_offers import authorize, take
from test_ledger_recovery import command

RAILS=('alipay','wechat','bank')


def merchant(exchange, case, name, price):
    token, uid, creds=case.user(name)
    custody=exchange.deposit(token,155)
    f=exchange.f
    f.cmd(token,'merchant_apply')
    f.cmd(case.admin,'merchant_review',target=uid,decision='approved',required='100',reason='已确认隔离链入资')
    f.cmd(token,'merchant_pledge',quantity='100')
    return token,uid,case.ad(token,price,stock='45',rails=RAILS),custody,creds


def change(f,token,peer,previous='0',blocked=True,nonce=None):
    return f.api('/command',token,restriction(peer,blocked,previous),nonce or uuid.uuid4().hex)


def run(previous):
    target=fixture.BIN
    with ExitStack() as stack:
        stack.callback(setattr,fixture,'BIN',target)
        if previous:fixture.BIN=previous
        e=FundedExchange(stack);f=e.f
        case=AdHelpers();case.f=f;case.admin=e.admin
        m,mid,ad,custody,_=merchant(e,case,'原广告方','7')
        m2,mid2,alternate,_,_=merchant(e,case,'备用广告方','7.20')
        b,bid,_=case.user('原买方')
        order=f.cmd(b,'p2p_order',ad=ad,channel='bank',quantity='2')['id']
        f.cmd(b,'p2p_step',id=order,step='paid',payerReference='ORIGINAL-BANK')
        old=authorize(f,b,ad)
        independent=authorize(f,b,alternate,price='7.20',amount='1')
        express=case.preview(b,'2')
        with closing(sqlite3.connect(f.db)) as before:
            prior_writer=bool(previous and not before.execute("SELECT 1 FROM sqlite_schema WHERE name='c2c_block_changes'").fetchone())
        if previous:
            f.stop();fixture.BIN=target;f.start()
        minor=take(f,b,independent)['id']
        f.cmd(b,'p2p_step',id=minor,step='paid',payerReference='OTHER-BANK')
        f.release(m2,minor)
        orders={'bank':order}
        another,_,_=case.user('另外的主动买方')
        for rail in ('alipay','wechat'):
            oid=f.cmd(another,'p2p_order',ad=ad,channel=rail,quantity='2')['id']
            f.cmd(another,'p2p_step',id=oid,step='paid',payerReference='VERIFIED-'+rail)
            orders[rail]=oid
        reserve=(case.wallet(m,field='held'),case.wallet(m,'merchant_bond',field='held'))
        with second_service(f) as peer:
            guard=change(peer,b,mid)
            other_guard=change(peer,another,mid)
            take(f,b,old,want=409)
            case.place(b,express,want=409)
            for rail in RAILS:
                authorize(peer,b,ad,channel=rail,want=409)
            assert reserve==(case.wallet(m,field='held'),case.wallet(m,'merchant_bond',field='held'))
            # Previously paid orders may still be serviced without reopening the relationship.
            for rail in ('alipay','wechat'):f.release(m,orders[rail])
            for rail in RAILS:assert case.preview(b,'2',rail=rail)['merchant']==mid2
            if prior_writer:
                # A rolling deployment can leave an older, otherwise healthy writer on this ledger.
                fixture.BIN=previous
                try:
                    with second_service(f) as legacy:
                        earlier=authorize(legacy,b,ad,amount='1')
                        assert earlier['merchant']==mid
                        nonce=uuid.uuid4().hex
                        take(legacy,b,earlier,nonce=nonce,want=(409,422,500))
                        with closing(sqlite3.connect(f.db)) as db:
                            assert not db.execute('SELECT 1 FROM commands WHERE uid=? AND nonce=?',(bid,nonce)).fetchone()
                            assert db.execute('SELECT COUNT(*) FROM p2p_orders').fetchone()==(4,)
                        assert case.wallet(m,field='held')==reserve[0]-4
                finally:
                    fixture.BIN=target
            f.cmd(b,'p2p_message',order=order,body='请通过本单核对银行到账')
            f.cmd(e.admin,'user_control',target=mid,field='frozen',value=True,reason='逐单核对银行入账')
            review=f.api('/c2c/reviews?order='+order,b)['items'][0]['seq']
            staff=f.api('/login',data=f.staff['客服坐席'])['token']
            f.cmd(staff,'c2c_review_room',review=review,party='buyer')
            f.cmd(e.admin,'p2p_step',id=order,step='resolve_release',reason='单人复核',want=422)
            proposal=f.cmd(staff,'bond_propose',order=order,review=review,quantity='0.25',disposition='resolve_release',reason='核实到账并从保证金单独赔付')['id']
            f.cmd(staff,'bond_review',id=proposal,decision='approved',reason='同人复核',want=403)
            nonce=uuid.uuid4().hex
            vote=dict(id=proposal,decision='approved',reason='独立核实原订单与担保')
            final=peer.cmd(e.admin,'bond_review',nonce=nonce,**vote)
            assert f.cmd(e.admin,'bond_review',nonce=nonce,**vote)==final
            f.cmd(e.admin,'user_control',target=mid,field='frozen',value=False,reason='复核已完成')
            assert f.api('/c2c/blocks?peer='+mid,b)['item']['blocked']
            change(f,b,mid,guard['revision'],False)
            change(peer,another,mid,other_guard['revision'],False)
            # The pair restriction changed during the original signature's lifetime.
            take(f,b,old,want=409);case.place(b,express,want=409)
            f.cmd(m,'merchant_bond_topup',quantity='0.25',expectedPosted='99.75',expectedRequired='100')
            new_ad=case.ad(m,'7',stock='5',high='5',rails=RAILS)
            q=authorize(f,b,new_ad,amount='1')
            fresh=take(peer,b,q)['id']
            f.cmd(b,'p2p_step',id=fresh,step='paid',payerReference='AFTER-UNBLOCK')
            f.release(m,fresh)
        assert e.node.token_balance(custody)==155*10**6
        assert str(case.wallet(b))=='4.25' and case.wallet(another)==4 and case.wallet(m,'merchant_bond',field='held')==100
        assert all(case.read(b if rail=='bank' else another,oid)['state']=='filled' for rail,oid in orders.items())
        audit=case.audit()['summary']
        assert (audit['blockedRelationships'],audit['checkedCounterpartyOrders'],audit['mismatches'])==(0,1,0)
        secret=f.path/'key';recipient=command(f,'ledger-recovery-key',secret)['recipient']
        authority=command(f,'ledger-backup-authority')['authority']
        command(f,'backup-ledger',recipient,f.path/'backup')
        command(f,'restore-ledger',f.path/'backup',authority,secret,f.path/'copy')
        tables=('c2c_block_changes','c2c_block_heads','c2c_block_bookings','merchant_claims','p2p_orders','wallets','movements')
        with closing(sqlite3.connect(f.db)) as live,closing(sqlite3.connect(f.path/'copy/exchange.sqlite3')) as recovered:
            for table in tables:
                query='SELECT * FROM '+table+' ORDER BY 1,2'
                assert list(live.execute(query))==list(recovered.execute(query)),table
        f.cli('audit-wallets');case.tearDown()
        print(json.dumps(dict(rails=3,firstMerchantFundedUSDT=155,priorOrdersReleased=3,
          independentApprovals=1,bondCompensation='0.25',buyerReceived='8.25',restoredBond='100',
          upgraded=bool(previous),legacyWriterRefused=prior_writer,encryptedRestore=True,mismatches=0)))

if __name__=='__main__':
    args=argparse.ArgumentParser(description=__doc__);args.add_argument('--upgrade-from',type=Path)
    run(args.parse_args().upgrade_from)
