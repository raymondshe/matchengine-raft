"""Exercise three C2C rails, native deposits, a version transition and verified offline recovery."""
import json
import os
import uuid
from contextlib import ExitStack
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch

from run_insurance_settlements import FundedExchange
from run_spot_deliveries import c2c_funded_traders
from run_trade_commissions import publish
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_spot_pegs import terms, ticket


def main():
    with ExitStack() as stack:
        exchange=FundedExchange(stack)
        f,case,merchant,buyer,owner=c2c_funded_traders(exchange)
        publish(exchange,'spot','ETH',500,1000)
        case.order(merchant,'sell','.004',1990)
        case.order(merchant,'sell','.006',2000)
        body=ticket(qty='.015',price='2050',**terms(offset=1))
        nonce=uuid.uuid4().hex
        previous=os.environ.get('EXCHANGE_PREVIOUS_SERVER')
        if previous:
            with patch('fixture.BIN',Path(previous)):
                peer=stack.enter_context(second_service(f))
            peer.cmd(buyer,'spot_peg_order',nonce=nonce,want=422,**body)
            assert case.wallet(buyer,'spot')==36
        r=f.cmd(buyer,'spot_peg_order',nonce=nonce,**body)
        assert r['spotPeg']['peggedPrice']=='2000' and r['spotPeg']['submittedPrice']=='2050'
        assert (r['state'],r['filled'],r['remaining'])==('open','0.01','0.005')
        if previous:assert peer.cmd(buyer,'spot_peg_order',nonce=nonce,**body)==r
        receipt=f.api('/orders/receipt?order='+r['id']+'&pricingRevision=0',buyer)
        assert receipt['owner']==owner and receipt['pricing']==r['spotPeg']
        assert receipt['executionSummary']['averagePrice']=='1996'
        for fill in receipt['items']:
            detail=f.api('/spot/settlements/receipt?order='+r['id']+'&fill='+fill['seq'],buyer)
            assert detail['owner']==owner
        f.cmd(buyer,'cancel_order',id=r['id'])
        assert case.wallet(buyer,'spot')==Decimal('16.04') and case.wallet(buyer,'spot','ETH')==Decimal('0.00999')
        assert case.wallet(buyer,'spot',field='held')==0
        for audit in ('audit-wallets','audit-spot-pegs','audit-spot-settlements','audit-trade-fees','audit-order-limits'):
            assert command(f,audit)['mismatches']==0
        command(f,'audit-c2c')
        key=f.path/'spot-peg.agekey'; recipient=command(f,'ledger-recovery-key',key)['recipient']
        authority=command(f,'ledger-backup-authority')['authority']
        bundle=f.path/'bundle';review=f.path/'review'
        command(f,'backup-ledger',recipient,bundle)
        assert command(f,'restore-ledger',bundle,authority,key,review)['state']=='review'
        assert command(f,'audit-spot-pegs',db=review/'exchange.sqlite3')==dict(available=True,orders=1,mismatches=0)
        case.tearDown()
        print(json.dumps(dict(rails=3,bondUSDT=100,privateChain=True,purchasedUSDT=36,actualSpentUSDT='19.96',
                              receivedETH='0.00999',releasedUSDT=10,netRemainingUSDT='16.04',oldWriter=bool(previous),
                              restored=1,mismatches=0)))


if __name__=='__main__':main()
