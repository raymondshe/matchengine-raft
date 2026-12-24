"""Trace bonded C2C funds into a real trigger, including an in-flight binary upgrade and signed restore."""
import json
import os
import sqlite3
import uuid
from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch

from run_insurance_settlements import FundedExchange
from run_spot_deliveries import c2c_funded_traders
from run_trade_commissions import publish
from test_c2c_incoming import second_service
from test_condition_pegs import leg
from test_ledger_recovery import command
from test_spot_pegs import ticket


def execution_state(f):
    with closing(sqlite3.connect(f.db.as_uri()+'?mode=ro',uri=True)) as db:
        db.execute('BEGIN')
        tables=('orders','fills','wallets','movements','spot_plans','spot_order_lists',
                'spot_condition_peg_samples','spot_list_peg_activations','commands')
        return {t:frozenset(db.execute('SELECT * FROM '+t)) for t in tables}


def match(f,peer,actor,body):
    nonce=uuid.uuid4().hex
    if peer:
        before=execution_state(f)
        peer.cmd(actor,'order',nonce=nonce,want=(422,500),**body)
        assert execution_state(f)==before, 'an incompatible match changed financial records'
    accepted=f.cmd(actor,'order',nonce=nonce,**body)
    if peer:
        assert peer.cmd(actor,'order',nonce=nonce,**body)==accepted
    return accepted


def main():
    with ExitStack() as stack:
        e=FundedExchange(stack)
        f,c,m,b,owner=c2c_funded_traders(e)
        publish(e,'spot','ETH',500,1000)
        driver,_,_=c.user('trigger-buyer')
        e.deposit(driver,15)
        c.move(driver,'spot',15)
        c.order(m,'sell','.003',2000)
        c.order(b,'buy','.003',2000)
        fields=dict(symbol='ETH',wallet='spot',side='buy',quantity='.01',stopLoss=leg(2010,offset=1))
        previous=os.environ.get('EXCHANGE_PREVIOUS_SERVER')
        peer=None
        if previous:
            with patch('fixture.BIN',Path(previous)):
                peer=stack.enter_context(second_service(f))
            before=execution_state(f)
            unavailable=peer.cmd(b,'spot_peg_condition',want=422,**fields)
            assert unavailable.get('error') and execution_state(f)==before
        accepted=f.cmd(b,'spot_peg_condition',**fields)
        assert accepted['reserved']=='20.1'
        for price,quantity in [(2010,'.003'),(2020,'.01'),(2030,'.01')]:
            c.order(m,'sell',quantity,price)
        trigger=match(f,peer,driver,ticket(qty='.003',price='2010'))
        first=f.api('/orders/receipt?order='+trigger['id'],driver)['items'][0]
        row=f.api('/spot/conditions?id='+accepted['id'],b)['items'][0]
        assert row['owner']==owner and row['state']=='filled' and row['observedSeq']==first['seq']
        sample=row['executionPricing']
        assert sample['fill']==first['seq'] and sample['quote']['levels']==['2020','2030']
        receipt=f.api('/orders/receipt?order='+row['order']['id']+'&pricingRevision=0',b)
        assert receipt['pricing']==sample['quote'] and receipt['executionSummary']['quoteAmount']=='20.2'
        posting=f.api('/spot/settlements/receipt?order='+row['order']['id']+'&fill='+receipt['items'][0]['seq'],b)
        assert posting['owner']==owner and posting['outgoing']['spent']=='20.2' and posting['incoming']['available']=='0.00999'
        assert c.wallet(b,'spot')==Decimal('9.8') and c.wallet(b,'spot','ETH')==Decimal('.012987')
        assert c.wallet(b,'spot',field='held')==0 and c.wallet(m,'merchant_bond',field='held')==100
        follow=dict(sizing='net',stopLoss=leg(1850))
        working=f.cmd(driver,'spot_peg_list',**ticket(qty='.003',price='1980',followUp=follow))
        match(f,peer,m,ticket('sell',qty='.003',price='1980'))
        item=f.api('/spot/order-lists?id='+working['id'],driver)['items'][0]
        assert item['state']=='armed' and item['activationFill']['price']=='1980'
        f.cmd(driver,'cancel_spot_condition',id=item['plan'])
        audits=('audit-condition-pegs','audit-wallets','audit-spot-pegs','audit-spot-settlements',
                'audit-trade-fees','audit-spot-lists','audit-order-limits')
        checked={a:command(f,a) for a in audits}
        assert all(r['mismatches']==0 for r in checked.values())
        assert checked['audit-condition-pegs']==dict(available=True,legs=2,samples=1,orders=1,listActivations=1,mismatches=0)
        assert f.api('/spot/conditions/pegs/audit',e.admin)==checked['audit-condition-pegs']
        c2c=command(f,'audit-c2c')
        key=f.path/'condition-peg.agekey'
        recipient=command(f,'ledger-recovery-key',key)['recipient']
        authority=command(f,'ledger-backup-authority')['authority']
        bundle=f.path/'archive'
        review=f.path/'review'
        command(f,'backup-ledger',recipient,bundle)
        assert command(f,'restore-ledger',bundle,authority,key,review)['state']=='review'
        for a in audits:
            assert command(f,a,db=review/'exchange.sqlite3')==checked[a]
        restored=command(f,'audit-c2c',db=review/'exchange.sqlite3')['summary']
        assert restored.pop('asOfMs') >= c2c['summary'].pop('asOfMs')
        assert restored==c2c['summary']
        c.tearDown()
        print(json.dumps(dict(rails=3,bondUSDT=100,privateChain=True,purchasedUSDT=36,trigger='2010',
                              selectedLimit='2030',childSpentUSDT='20.2',netChildETH='0.00999',
                              remainingUSDT='9.8',mixedVersionChecks=2 if previous else 0,restored=True,mismatches=0)))


if __name__=='__main__':
    main()
