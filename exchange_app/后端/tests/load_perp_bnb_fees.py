"""Concurrent funded USD-M fee settlement and owner pagination on two local service processes."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
import sqlite3
import time
import uuid

from run_evm_withdrawals import LocalChain
from run_insurance_settlements import FundedExchange
from run_trade_commissions import publish
from test_c2c_incoming import second_service


def main():
    accounts, rounds = 4, 96
    with ExitStack() as stack:
        exchange = FundedExchange(stack, capacity=2*accounts)
        node = LocalChain(56)
        stack.callback(node.close)
        f = exchange.f
        f.stop(); f.env['BSC_RPC_URL'] = node.url; f.start()
        publish(exchange, 'perp', 'SOL', 500, 1000)
        users=[]
        for index in range(2*accounts):
            trader,uid,_=exchange.trader('perp-bnb-load-'+str(index),1000)
            address=node.accounts[index+2].lower()
            f.cli('add-address','BSC',address)
            assert f.cmd(trader,'address',network='BSC')['address'].lower()==address
            stamp=int(node.call('eth_getBlockByNumber','latest',False)['timestamp'],16)
            node.call('evm_setNextBlockTimestamp',max(stamp+1,int(time.time())))
            tx=node.send_asset('BNB',address,1);node.finalize()
            assert f.verify(trader,'BSC',tx)['amount']=='1'
            exchange.case.move(trader,'futures','.1','BNB')
            f.cmd(trader,'set_perp_bnb_fee',enabled=True,expected='0')
            users.append((trader,uid))
        with second_service(f) as peer:
            for who,_ in users[:accounts]:
                exchange.order(who,'sell',Decimal(rounds)/10,100)
            def take(index):
                count=0
                who,_=users[accounts+index]
                for j in range(rounds):
                    terms=dict(kind='order',side='buy',type='limit',price='100',quantity='0.1',venue='perp',symbol='SOL',leverage=10)
                    nonce=uuid.uuid4().hex
                    a,b=(f,peer) if (j+index)%2 else (peer,f)
                    row=a.api('/command',who,terms,nonce)
                    assert row['state']=='filled'
                    if j%12==0:
                        assert b.api('/command',who,terms,nonce)==row
                        count+=1
                return count
            def read(index):
                who,_=users[index]
                for i in range(rounds//2):
                    page=(peer if i%2 else f).api('/fees/bnb',who)
                    assert page['futures']['enabled'] and all(r['wallet']=='futures' and r['discount']['wallet']=='futures' for r in page['items'])
                return rounds//2
            began=time.monotonic()
            with ThreadPoolExecutor(2*accounts) as workers:
                takes=[workers.submit(take,i) for i in range(accounts)]
                reads=[workers.submit(read,i) for i in range(accounts)]
                retries=sum(t.result() for t in takes)
                read_count=sum(t.result() for t in reads)
            elapsed=time.monotonic()-began
        rows=accounts*rounds
        for index,(who,uid) in enumerate(users):
            ids=set();before=''
            unit=Decimal('.00001125') if index<accounts else Decimal('.0000225')
            while True:
                data=f.api('/fees/bnb'+before,who)
                for item in data['items']:
                    assert item['id'] not in ids and Decimal(item['discount']['quotedBnb'])==unit
                    ids.add(item['id'])
                if not data['next']:break
                before='?before='+data['next']
            assert len(ids)==rounds and Decimal(data['futures']['availableBnb'])==Decimal('.1')-unit*rounds
        with closing(sqlite3.connect(f.db.as_uri()+'?mode=ro',uri=True)) as db:
            assert db.execute("SELECT count(*) FROM fills WHERE venue='perp'").fetchone()==(rows,)
            assert db.execute("SELECT count(*) FROM bnb_fee_fills WHERE state='applied'").fetchone()==(2*rows,)
            assert db.execute("SELECT free FROM wallets WHERE uid='@reserve' AND wallet='commissions' AND asset='BNB'").fetchone()==(rows*3375,)
        for command in ('audit-wallets','audit-perp-closes','audit-trade-fees'): f.cli(command)
        print(f'{rows} fills, {rows*2} BNB fee debits, {retries} idempotent retries, {read_count} concurrent reads, {elapsed:.2f}s matching interval; treasury and eight account histories reconciled.')


if __name__=='__main__':main()
