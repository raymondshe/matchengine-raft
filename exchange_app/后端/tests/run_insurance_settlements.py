"""Fund the Rust exchange from a local EVM token, then independently reconcile a forced SOLUSDT close."""
from contextlib import ExitStack, closing
from decimal import Decimal
from urllib.parse import urlsplit
import json
import sqlite3
import time
import uuid

from fixture import Instance
from run_evm_withdrawals import LocalChain, TOKEN
from test_platform import PlatformCase


class FundedExchange:
    def __init__(self, stack, *, host=None, capacity=16):
        self.node = LocalChain(1, accounts=capacity+4)
        stack.callback(self.node.close)
        self.node.install_token()
        self.node.send(TOKEN, data='0x40c10f19'+self.node.payer[2:].rjust(64,'0')+format(10**12,'064x'))
        self.next_address = iter(self.node.accounts[2:])
        self.f = stack.enter_context(Instance())
        self.f.stop()
        self.f.env['ETH_RPC_URL'] = self.node.url
        if host:
            port=urlsplit(self.f.base).port
            self.f.env['EXCHANGE_BIND']=host+':'+str(port)
            self.f.base='http://'+host+':'+str(port)
        self.f.start()
        self.case=PlatformCase();self.case.f=self.f
        self.admin=self.f.api('/login',data=self.f.staff['平台管理员'])['token']

    def address(self):
        address=next(self.next_address)
        self.f.cli('add-address','ERC20',address)
        return address.lower()

    def transfer(self, address, amount):
        units=int(Decimal(str(amount))*10**6)
        before=self.node.token_balance(address)
        # Anvil can still be on the genesis second after the API has allocated an address.
        previous=int(self.node.call('eth_getBlockByNumber','latest',False)['timestamp'],16)
        self.node.call('evm_setNextBlockTimestamp',max(previous+1,int(time.time())))
        txid=self.node.send_asset('USDT',address,amount)
        self.node.finalize()
        assert int(self.node.call('eth_getTransactionReceipt',txid)['status'],16)==1
        assert self.node.token_balance(address)-before==units
        return txid

    def deposit(self, token, amount):
        address=self.address()
        assert self.f.cmd(token,'address',network='ERC20')['address'].lower()==address
        txid=self.transfer(address,amount)
        self.f.verify(token,'ERC20',txid)
        return address

    def trader(self,name,amount=3000):
        token,uid,credentials=self.case.user(name)
        self.deposit(token,amount)
        self.case.move(token,'futures',amount)
        return token,uid,credentials

    def order(self, token, side, quantity, price):
        return self.case.order(token,side,str(quantity),price,venue='perp',sym='SOL',leverage=10)

    def mark(self,price):
        self.f.prices['SOL']=price
        def settled():
            market = self.f.api('/market?venue=perp&symbol=SOL')
            run = market.get('riskSettlement') or {}
            return market['mark']['price'] == str(price) and run.get('stage', 'done') == 'done' and not run.get('waitingSamples')
        self.case.wait_for(settled, 55)

    def seed(self):
        self.long,self.buyer,self.credentials=self.trader('winner')
        self.short,self.seller,_=self.trader('liquidated')
        self.maker,_,_=self.trader('market-maker')
        self.order(self.long,'buy',2,100);self.order(self.short,'sell',2,100)
        self.origin=self.f.api('/positions/risk?symbol=SOLUSDT',self.long)['selected']['id']
        self.mark(105)
        self.order(self.short,'sell','.5',111)
        self.order(self.maker,'sell','.5',112)
        self.order(self.maker,'sell','.5',113)
        self.order(self.maker,'sell','.5',114.5)

    def check(self):
        with closing(sqlite3.connect(self.f.db)) as db:
            receipts=db.execute("SELECT CASE WHEN d.seq IS NULL THEN l.route ELSE 'adl' END,c.quantity,c.exit,l.paid,l.fill_seq FROM perp_liquidations l JOIN contracts c ON c.id=l.contract LEFT JOIN perp_adl_executions d ON d.seq=l.seq ORDER BY l.seq").fetchall()
            assert [(mode,q,p,paid) for mode,q,p,paid,_ in receipts]==[
                ('book',50_000_000,112*10**8,10**8),('book',50_000_000,113*10**8,150_000_000),
                ('paired',62_500_000,114*10**8,250_000_000),('adl',37_500_000,110*10**8,0)],receipts
            for mode,q,p,_,seq in receipts:
                if mode=='book':assert db.execute("SELECT quantity,price FROM fills WHERE seq=?",(seq,)).fetchone()==(q,p)
                else:assert seq is None
            assert db.execute("SELECT SUM(free_delta) FROM movements WHERE reason='强平保险基金到账' AND uid=?",(self.buyer,)).fetchone()[0]==5*10**8
            assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='futures' AND asset='USDT'",(self.buyer,)).fetchone()==(3005*10**8,20*10**8)
            assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='futures' AND asset='USDT'",(self.seller,)).fetchone()==(2980*10**8,0)
            assert db.execute("SELECT SUM(amount) FROM deposits WHERE asset='USDT'").fetchone()[0]==9005*10**8
        close_rows=self.f.api('/positions/settlements?scope=platform',self.admin)['items']
        assert [(i['state'],i['side'],i['quantity'],i['price'],i['margin'],i['realizedPnl'],i['walletChange']) for i in close_rows]==[
            ('liquidated','short','0.5','113','5','-5','0'),('liquidated','short','0.5','112','5','-5','0')]
        assert all(i['pnlMovement'] and i['returnMovement'] is None for i in close_rows)
        self.f.cli('audit-perp-closes')
        self.f.cli('audit-insurance')
        self.case.tearDown()


def main():
    with ExitStack() as stack:
        e=FundedExchange(stack)
        e.deposit(e.admin,5)
        e.f.cmd(e.admin,'fund_insurance',symbol='SOL',quantity='5',nonce=uuid.uuid4().hex)
        e.seed();e.mark(114);e.check()
        e.f.stop();e.f.start();e.check()
        print(json.dumps({'verifiedOnChainUSDT':9005,'positiveBookFills':2,'liquidatedSOL':2,
                          'initialFundUSDT':5,'coveredUSDT':5,'adlAbsorbedUSDT':1.5,'uncoveredUSDT':0,'ledgerDifferences':0}))


if __name__=='__main__':main()
