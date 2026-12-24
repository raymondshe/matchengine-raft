"""Confirm actual Ether and ERC20 transfers from Anvil through the Rust wallet, book and support."""
from contextlib import ExitStack
from decimal import Decimal
import time

from run_insurance_settlements import FundedExchange


def funded_recipient(exchange,label):
    f,case,node=exchange.f,exchange.case,exchange.node
    user,uid,credentials=case.user(label)
    target=exchange.address()
    assert f.cmd(user,'address',network='ERC20')['address']==target
    before=int(node.call('eth_getBalance',target,'latest'),16)
    last=int(node.call('eth_getBlockByNumber','latest',False)['timestamp'],16)
    node.call('evm_setNextBlockTimestamp',max(last+1,int(time.time())))
    dust=node.send(target,value=9999999999)
    native=node.send_asset('ETH',target,'0.125000000000000001')
    before_tokens=node.token_balance(target)
    usdt=node.send_asset('USDT',target,'25.123456')
    node.finalize()
    assert int(node.call('eth_getBalance',target,'latest'),16)-before==125000010000000000
    assert node.token_balance(target)-before_tokens==25123456
    return dict(user=user,uid=uid,credentials=credentials,address=target,dust=dust,eth=native,usdt=usdt)


def check_receipts(exchange,recipient):
    f,case=exchange.f,exchange.case
    token=recipient['user']
    def rows(asset):
        return f.api('/deposits/history?network=ERC20&asset='+asset,token)['items']
    case.wait_for(lambda:len(rows('ETH'))==2 and len(rows('USDT'))==1,seconds=75)
    eth,dust=rows('ETH')
    stable=rows('USDT')[0]
    assert (eth['txid'],eth['native'],eth['amount'],eth['remainder'])==(recipient['eth'],'0.125000000000000001','0.12500001','0')
    assert (dust['txid'],dust['amount'],dust['remainder'])==(recipient['dust'],'0','0.000000009999999999')
    assert (stable['txid'],stable['amount'])==(recipient['usdt'],'25.123456')
    for row in [eth,dust,stable]:
        canonical=exchange.node.call('eth_getTransactionReceipt',row['txid'])
        assert int(canonical['status'],16)==1 and canonical['blockHash']==row['blockHash']
        assert row['height']==int(canonical['blockNumber'],16)
        assert f.verify(token,'ERC20',row['txid'])['new']==0
    assert case.wallet(token,asset='ETH')==Decimal('0.12500001') and case.wallet(token)==Decimal('25.123456')
    return eth


def run():
    with ExitStack() as stack:
        e=FundedExchange(stack)
        recipient=funded_recipient(e,'ETH收款方')
        e.f.stop();e.f.start()
        eth=check_receipts(e,recipient)
        buyer,_,_=e.case.user('USDT买方')
        e.deposit(buyer,50)
        e.case.move(buyer,'spot',50)
        e.case.move(recipient['user'],'spot','.025','ETH')
        e.case.order(buyer,'buy','.025','2000')
        sold=e.case.order(recipient['user'],'sell','.025','2000')
        receipt=e.f.api('/orders/receipt?order='+sold['id'],recipient['user'])
        assert receipt['detail']['state']=='filled'
        key={'type':'deposit','network':'ERC20','id':eth['txid'],'index':-1}
        ticket=e.f.cmd(recipient['user'],'ticket',receipt=key,body='请核对这笔 ETH 的原币数量和到账尾数')['id']
        agent=e.f.api('/login',data=e.f.staff['客服坐席'])['token']
        e.f.cmd(agent,'claim_ticket',id=ticket)
        room=e.f.api('/tickets/'+ticket+'/messages',agent)
        assert room['caseReceipt']['current']['native']==eth['native'] and room['caseReceipt']['current']['blockHash']==eth['blockHash']
        reply=e.f.cmd(agent,'message',id=ticket,body='已核对链上回执与资金账户到账记录')['seq']
        assert any(str(msg['seq'])==str(reply) for msg in e.f.api('/tickets/'+ticket+'/messages',recipient['user'])['messages'])
        e.f.cli('audit-support')
        audit=e.f.api('/staff/ledger/audit',e.admin)
        assert audit['mismatches']==0
        print('finalized ETH',eth['native'],'credited',eth['amount'],'USDT 25.123456',
              'spot filled',receipt['detail']['filled'],'ETH','support reply',reply,'ledger mismatches',audit['mismatches'])


if __name__=='__main__':
    run()
