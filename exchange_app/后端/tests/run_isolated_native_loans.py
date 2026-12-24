"""Use isolated Bitcoin Core, Solana validator and EVM nodes to fund actual lending reserves."""
import json
import sqlite3
import tempfile
import time
from contextlib import ExitStack,closing
from decimal import Decimal

from fixture import Instance
from run_btc_withdrawals import BitcoinLab
from run_evm_withdrawals import LocalChain
from run_sol_withdrawals import Validator,until
from test_platform import PlatformCase


def exercise(symbol):
    with ExitStack() as stack:
        network = 'BSC' if symbol=='BNB' else symbol
        if symbol=='BTC':
            chain=BitcoinLab(); stack.callback(chain.close)
            f=stack.enter_context(Instance(btc_lab=chain.env))
            address=lambda _:chain.addr()
            def send(dest,amount):
                tx=chain.transfer(dest,amount);chain.mine(6);chain.sync();return tx
            add=lambda dest:f.cli('add-btc-regtest-address',dest)
        elif symbol=='SOL':
            chain=Validator(stack.enter_context(tempfile.TemporaryDirectory(prefix='isolated-sol-')))
            stack.callback(chain.close)
            f=stack.enter_context(Instance(sol_lab=chain.route()))
            address=lambda i:chain.key('receiver'+str(i))[1]
            def send(dest,amount):
                tx=chain.pay(dest,amount)
                until(lambda:chain.rpc('getTransaction',tx,{'encoding':'json','commitment':'finalized','maxSupportedTransactionVersion':1}))
                return tx
            add=lambda dest:f.cli('add-sol-lab-address',dest)
        else:
            chain=LocalChain(56);stack.callback(chain.close)
            eth=LocalChain(1);stack.callback(eth.close);eth.install_token()
            f=stack.enter_context(Instance())
            f.stop();f.env.update(BSC_RPC_URL=chain.url,ETH_RPC_URL=eth.url);f.start()
            address=lambda i:chain.accounts[3+i].lower()
            def send(dest,amount):
                chain.call('evm_setNextBlockTimestamp',max(int(time.time()),int(chain.call('eth_getBlockByNumber','latest',False)['timestamp'],16)+1))
                tx=chain.send_asset('BNB',dest,amount);chain.finalize();return tx
            add=lambda dest:f.cli('add-address','BSC',dest)
        c=PlatformCase();c.f=f
        admin=f.api('/login',data=f.staff['平台管理员'])['token']
        trader,uid,_=c.user('native-margin')
        q={'BTC':Decimal('.002'),'BNB':Decimal('.3'),'SOL':Decimal('.5')}[symbol]
        price=f.prices[symbol];wallet='margin:'+symbol
        for i,(token,amount) in enumerate(((admin,3*q),(trader,q))):
            dest=address(i);add(dest)
            assert f.cmd(token,'address',network=network)['address'].lower()==dest.lower()
            tx=send(dest,str(amount))
            f.verify(token,network,tx);assert f.verify(token,network,tx)['new']==0
            assert c.wallet(token,'funding',symbol)==amount
        f.cmd(admin,'fund_pool',asset=symbol,quantity=str(3*q))
        c.move(trader,wallet,q,symbol)
        f.cmd(trader,'borrow',symbol=symbol,asset=symbol,quantity=str(q))
        # Borrowed funds remain in this pair even when the other margin wallets are empty.
        new=c.order(trader,'sell',3*q,price,sym=symbol,wallet=wallet,sideEffectType='MARGIN_BUY',maxBorrow=str(q))
        assert c.wallet(trader,wallet,symbol,'held')==3*q
        f.cmd(trader,'cancel_order',id=new['id'])
        account=c.me(trader)['marginAccounts'][symbol]
        assert Decimal(account['assets'][symbol]['principal'])==q
        f.cmd(trader,'repay',symbol=symbol,asset=symbol,repayAll=True)
        if symbol=='BNB':
            # Both confirmed currencies are available in the EVM integration mode.
            buyer,_,_=c.user('funded-counterparty')
            dest=eth.accounts[6].lower();f.cli('add-address','ERC20',dest)
            assert f.cmd(buyer,'address',network='ERC20')['address'].lower()==dest
            eth.call('evm_setNextBlockTimestamp',max(int(time.time()),int(eth.call('eth_getBlockByNumber','latest',False)['timestamp'],16)+1))
            tx=eth.send_asset('USDT',dest,300);eth.finalize();f.verify(buyer,'ERC20',tx)
            c.move(buyer,'spot',300)
            c.order(trader,'sell',q,price,sym=symbol,wallet=wallet)
            assert c.order(buyer,'buy',q,price,sym=symbol)['state']=='filled'
            assert c.wallet(buyer,'spot',symbol)>0
        f.cli('audit-isolated-margin');f.cli('audit-wallets');c.tearDown()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT count(*) FROM loans WHERE principal<>0 OR interest<>0').fetchone()==(0,)
            receipts=db.execute('SELECT count(*) FROM margin_loan_events WHERE uid=? AND symbol=?',(uid,symbol)).fetchone()[0]
            assert receipts==4
            return dict(symbol=symbol,confirmedDeposits=db.execute('SELECT count(*) FROM deposits').fetchone()[0],
                        lendingReceipts=receipts,fills=db.execute('SELECT count(*) FROM fills').fetchone()[0],differences=0)


if __name__=='__main__':
    for symbol in ('BNB','BTC','SOL'):
        print(json.dumps(exercise(symbol)),flush=True)
