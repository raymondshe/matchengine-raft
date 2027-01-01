"""Buy USDT on three C2C rails and trace two reverse market orders across versions and recovery."""
from contextlib import ExitStack, closing
from decimal import Decimal
import json
import os
from pathlib import Path
import sqlite3
import uuid
from unittest.mock import patch

from run_insurance_settlements import FundedExchange
from run_spot_deliveries import c2c_funded_traders
from run_trade_commissions import publish
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def main():
    with ExitStack() as stack:
        exchange=FundedExchange(stack)
        f,case,merchant,buyer,uid=c2c_funded_traders(exchange)
        publish(exchange,'spot','ETH',500,1000)
        case.order(merchant,'sell','.004',1990)
        case.order(merchant,'sell','.006',2000)
        buy=dict(venue='spot',symbol='ETH',wallet='spot',side='buy',type='market',price='2010',quoteOrderQty='35')
        nonce=uuid.uuid4().hex
        old=os.environ.get('EXCHANGE_PREVIOUS_SERVER')
        if old:
            with patch('fixture.BIN',Path(old)):
                peer=stack.enter_context(second_service(f))
            peer.cmd(buyer,'order',nonce=nonce,want=422,**buy)
            assert case.wallet(buyer,'spot')==36
        preview=f.api('/orders/quote-market',buyer,buy)
        assert preview['gross']=='19.96' and preview['net']=='0.00999'
        one=f.cmd(buyer,'order',nonce=nonce,**buy)
        if old:
            assert peer.cmd(buyer,'order',nonce=nonce,**buy)==one
        assert one['state']=='expired' and one['quoteOrder']['returned']=='15.04'
        case.order(merchant,'buy','.005',2000)
        sell={**buy,'side':'sell','quoteOrderQty':'9.9','price':'2000'}
        p=f.api('/orders/quote-market',buyer,sell)
        assert p['sizedBase']=='0.0049'
        two=f.cmd(buyer,'order',maxSellQuantity=p['sizedBase'],**sell)
        assert two['state']=='filled' and two['quoteOrder']['net']=='9.7902'
        assert case.wallet(buyer,'spot')==Decimal('25.8302') and case.wallet(buyer,'spot','ETH')==Decimal('0.00509')
        for result in (one,two):
            order=result['id'];page=f.api('/orders/receipt?order='+order,buyer)
            assert page['detail']['quoteOrder']==result['quoteOrder']
            for row in page['items']:
                delivery=f.api('/spot/settlements/receipt?order='+order+'&fill='+row['seq'],buyer)
                assert delivery['quoteOrder']==result['quoteOrder'] and delivery['owner']==uid
        for audit in ('audit-wallets','audit-quote-market','audit-spot-settlements','audit-trade-fees'):
            assert command(f,audit)['mismatches']==0
        command(f,'audit-c2c')
        key=f.path/'quote.agekey';recipient=command(f,'ledger-recovery-key',key)['recipient']
        pin=command(f,'ledger-backup-authority')['authority']
        bundle=f.path/'bundle';review=f.path/'recovery'
        command(f,'backup-ledger',recipient,bundle)
        assert command(f,'restore-ledger',bundle,pin,key,review)['state']=='review'
        restored=review/'exchange.sqlite3'
        with closing(sqlite3.connect(restored)) as db:
            assert db.execute('SELECT COUNT(*) FROM spot_quote_orders').fetchone()==(2,)
        assert command(f,'audit-quote-market',db=restored)['mismatches']==0
        case.tearDown()
        print(json.dumps(dict(rails=3,bondUSDT=100,requestedBuyUSDT='35',spentUSDT='19.96',refundedUSDT='15.04',
                              buyNetETH='0.00999',sellNetUSDT='9.7902',restoredOrders=2,oldWriter=bool(old),mismatches=0)))


if __name__=='__main__':
    main()
