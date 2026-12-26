"""Trace private-chain USDT through bonded C2C settlement, then into a partially filled limit order."""
import json
import os
import sqlite3
from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch

from run_insurance_settlements import FundedExchange
from run_trade_commissions import publish
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def c2c_funded_traders(exchange):
    f = exchange.f
    case = AdHelpers()
    case.f, case.admin = f, exchange.admin
    merchant, mid, _ = case.user('delivery-merchant')
    buyer, uid, _ = case.user('delivery-customer')
    address = exchange.deposit(merchant, 160)
    tx = exchange.node.send_asset('ETH', address, 1)
    exchange.node.finalize()
    assert f.verify(merchant, 'ERC20', tx)['new'] == 1
    f.cmd(merchant, 'merchant_apply')
    f.cmd(case.admin, 'merchant_review', target=mid, decision='approved', required='100', reason='隔离链 USDT 担保已到账')
    f.cmd(merchant, 'merchant_pledge', quantity='100')
    listing = case.ad(merchant, '7', stock='36', high='36', rails=('alipay','wechat','bank'))
    for channel in ('alipay','wechat','bank'):
        oid=f.cmd(buyer,'p2p_order',ad=listing,channel=channel,quantity='12')['id']
        f.cmd(buyer,'p2p_step',id=oid,step='paid',payerReference='LOCAL-'+channel+'-'+oid)
        f.release(merchant,oid)
    assert case.wallet(buyer)==36 and case.wallet(merchant,'merchant_bond',field='held')==100
    case.move(buyer,'spot',36)
    case.move(merchant,'spot',1,'ETH')
    return f,case,merchant,buyer,uid


def main():
    with ExitStack() as stack:
        exchange = FundedExchange(stack)
        f,case,merchant,buyer,uid = c2c_funded_traders(exchange)
        publish(exchange,'spot','ETH',500,1000)
        case.order(merchant,'sell','.004',1990)
        case.order(merchant,'sell','.006',2000)
        previous=os.environ.get('EXCHANGE_PREVIOUS_SERVER')
        if previous:
            with patch('fixture.BIN',Path(previous)):
                worker=stack.enter_context(second_service(f))
        else:
            worker=stack.enter_context(second_service(f))
        oid=worker.cmd(buyer,'order',venue='spot',symbol='ETH',side='buy',type='limit',price='2010',quantity='.015')['id']
        case.f.cmd(buyer,'cancel_order',id=oid)
        rows=f.api('/orders/receipt?order='+oid,buyer)['items']
        assert len(rows)==2
        total=Decimal(0)
        net=Decimal(0)
        for entry in rows:
            r=f.api('/spot/settlements/receipt?order='+oid+'&fill='+entry['seq'],buyer)
            assert r['owner']==uid and r['evidence']=='posted' and len(r['movements'])==3
            total+=Decimal(r['outgoing']['spent'])
            net+=Decimal(r['incoming']['available'])
            for m in r['movements']:
                assert f.api('/spot/settlements/receipt?movement='+m['seq'],buyer)==r
        assert total==Decimal('19.96') and net==Decimal('.00999')
        assert case.wallet(buyer,'spot')==36-total and case.wallet(buyer,'spot','ETH')==net
        assert case.wallet(buyer,'spot',field='held')==0
        for audit in ['audit-wallets','audit-trade-fees','audit-spot-settlements']:
            assert command(f,audit)['mismatches']==0
        key=f.path/'delivery-recovery.agekey'
        recipient=command(f,'ledger-recovery-key',key)['recipient']
        authority=command(f,'ledger-backup-authority')['authority']
        command(f,'backup-ledger',recipient,f.path/'delivery-backup')
        review=f.path/'delivery-review'
        assert command(f,'restore-ledger',f.path/'delivery-backup',authority,key,review)['state']=='review'
        with closing(sqlite3.connect(review/'exchange.sqlite3')) as db:
            assert db.execute('SELECT COUNT(*) FROM spot_delivery_verified').fetchone()==(2,)
            assert db.execute('PRAGMA foreign_key_check').fetchall()==[]
        case.tearDown()
        print(json.dumps(dict(rails=3,usdtPurchased=36,usdtBond=100,spotFills=2,usdtSpent=str(total),
                              ethReceived=str(net),remainingHold=0,oldWriter=bool(previous),restoredReceipts=2,mismatches=0)))


if __name__=='__main__':
    main()
