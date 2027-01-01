"""Real EVM deposits followed by USD-M entry, close, fee receipts and scoped customer service."""
from contextlib import ExitStack, closing
from decimal import Decimal
import sqlite3
import time
from urllib.parse import urlencode

from run_evm_withdrawals import LocalChain
from run_insurance_settlements import FundedExchange
from run_trade_commissions import publish


def prepare(stack, host=None):
    exchange = FundedExchange(stack, host=host)
    f, case = exchange.f, exchange.case
    bsc = LocalChain(56)
    stack.callback(bsc.close)
    f.stop()
    f.env['BSC_RPC_URL'] = bsc.url
    f.start()
    user, uid, credentials = exchange.trader('perp-fee-owner', 500)
    short, _, _ = exchange.trader('perp-fee-short', 500)
    buyer, _, _ = exchange.trader('perp-fee-bid', 500)
    address = bsc.accounts[5].lower()
    f.cli('add-address', 'BSC', address)
    assert f.cmd(user,'address',network='BSC')['address'].lower() == address
    before = int(bsc.call('eth_getBalance',address,'latest'),16)
    stamp = int(bsc.call('eth_getBlockByNumber','latest',False)['timestamp'],16)
    bsc.call('evm_setNextBlockTimestamp',max(stamp+1,int(time.time())))
    txid = bsc.send_asset('BNB',address,1)
    bsc.finalize()
    assert int(bsc.call('eth_getTransactionReceipt',txid)['status'],16) == 1
    assert int(bsc.call('eth_getBalance',address,'latest'),16)-before == 10**18
    assert f.verify(user,'BSC',txid)['amount']=='1'
    case.move(user,'spot',1,'BNB')
    # A previously opened position and two live, non-crossing maker orders exist before the election.
    exchange.order(user,'buy',1,100)
    exchange.order(short,'sell',1,100)
    contract=f.api('/positions/risk?symbol=SOLUSDT',user)['selected']['id']
    publish(exchange,'perp','SOL',200,500)
    closing_order=case.order(user,'sell',1,101,sym='SOL',venue='perp',leverage=10,intent='close',contract=contract)['id']
    opening_order=exchange.order(user,'buy',1,99)['id']
    ticket=f.cmd(user,'ticket',receipt=dict(type='order',id=closing_order),body='核对本单合约手续费')['id']
    agent=f.api('/login',data=f.staff['客服坐席'])['token']
    f.cmd(agent,'claim_ticket',id=ticket)
    return exchange,dict(user=user,uid=uid,credentials=credentials,agent=agent,short=short,buyer=buyer,
                         opening=opening_order,closing=closing_order,ticket=ticket)


def match_and_check(e, person):
    f=e.f
    e.order(person['short'],'sell',1,99)
    e.order(person['buyer'],'buy',1,101)
    entries=f.api('/fees/entries?venue=perp&symbol=SOL',e.admin)['items']
    expected={person['opening']:('open','0.0198','0.00004455'),person['closing']:('close','0.0202','0.00004545')}
    rows=[r for r in entries if r['uid']==person['uid']]
    assert len(rows)==2
    for row in rows:
        intent, standard, bnb=expected[row['order']]
        query=dict(order=row['order'],fill=row['fill'])
        route='/fees/bnb/futures/receipt?'
        receipt=f.api(route+urlencode(dict(query,scope='platform')),e.admin)
        evidence=receipt['discount']
        assert (receipt['intent'],evidence['standard'],evidence['quotedBnb'])==(intent,standard,bnb)
        assert (evidence['wallet'],evidence['discountPercent'],evidence['state'],evidence['usdtPaid'])==('futures',10,'applied','0')
        assert (row['asset'],row['paid'])==('BNB',bnb)
        charge=next(m for m in receipt['movements'] if m['asset']=='BNB')
        assert charge['seq']==evidence['paymentMovement'] and Decimal(charge['freeDelta'])==-Decimal(bnb)
        assert Decimal(charge['balance']['freeBefore'])-Decimal(bnb)==Decimal(charge['balance']['freeAfter'])
        support=f.api(route+urlencode(dict(query,ticket=person['ticket'])),person['agent'],want=200 if intent=='close' else 403)
        if intent=='close':
            assert support['discount']==evidence and all('balance' not in m for m in support['movements'])
            fills=f.api('/fees/bnb/futures/fills?'+urlencode(dict(order=row['order'],ticket=person['ticket'])),person['agent'])
            assert fills['items']==[row['fill']]
    with closing(sqlite3.connect(f.db.as_uri()+'?mode=ro',uri=True)) as db:
        balances=dict(db.execute("SELECT wallet,free FROM wallets WHERE uid=? AND asset='BNB'",(person['uid'],)))
        assert balances['spot']==75_000_000 and balances['futures']==24_991_000,balances
        assert db.execute("SELECT free FROM wallets WHERE uid='@reserve' AND wallet='commissions' AND asset='BNB'").fetchone()==(9_000,)
    for audit in ('audit-support','audit-trade-fees','audit-perp-closes','audit-wallets'):
        f.cli(audit)


def main():
    with ExitStack() as stack:
        e,person=prepare(stack)
        e.case.move(person['user'],'futures','.25','BNB',source='spot')
        e.f.cmd(person['user'],'set_perp_bnb_fee',enabled=True,expected='0')
        match_and_check(e,person)
        print('Finalized ETH/BSC funding, futures BNB transfer, open and close fees, treasury, staff and ticket receipts reconciled.')


if __name__=='__main__':
    main()
