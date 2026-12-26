"""Signed H5, support and admin clients with an isolated Anvil deposit and real resting order."""
import json
import os
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from pathlib import Path
from threading import Event

HERE=Path(__file__).resolve().parent
os.environ.setdefault("EXCHANGE_TEST_SERVER",str(HERE.parent/"target/release/exchange-server"))
from run_insurance_settlements import FundedExchange
from run_spot_order_lists import fund_from_chain


def main():
    with ExitStack() as stack:
        exchange=FundedExchange(stack)
        f,case=exchange.f,exchange.case
        customer,uid,credentials=case.user('xlan-client')
        peer,_,_=case.user('xlan-maker')
        holding=os.environ.get('EXCHANGE_TEST_XLAN_HOLDING')=='1'
        size, cash = ('1.4', 2900) if holding else ('.3', 700)
        fund_from_chain(case,exchange.node,customer,'ETH',size)
        exchange.deposit(peer,cash)
        if os.environ.get('EXCHANGE_TEST_XLAN_LIMITS')=='1':
            address = f.cmd(customer,'address',network='ERC20')['address']
            f.verify(customer,'ERC20',exchange.transfer(address,500))
            case.move(customer,'margin:ETH',300)
            case.move(customer,'futures',200)
            f.cmd(exchange.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=200,takerPpm=500,expected='0')
        case.move(customer,'spot',size,'ETH')
        case.move(peer,'spot',cash)
        f.cmd(exchange.admin,'set_trade_fees',venue='spot',symbol='ETH',makerPpm=500,takerPpm=1000,expected='0')
        order=case.order(customer,'sell',size,2000)['id']
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='xlan',holding=holding,limits=os.environ.get('EXCHANGE_TEST_XLAN_LIMITS')=='1',base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                    customer=credentials,uid=uid,order=order,flags=str(f.path),
                    admin=f.staff['平台管理员'],support=f.staff['客服坐席'])
        stopped=Event()
        def match():
            for mode in ['earn','auto']:
                deadline=time.monotonic()+100
                while not (f.path/mode).exists():
                    if stopped.wait(.1):return
                    assert time.monotonic()<deadline,mode
                qty='1.2' if holding and mode=='earn' else '0.1'
                fill=case.order(peer,'buy',qty,2000)
                assert fill['filled']==qty
                (f.path/(mode+'.ready')).touch()
        with ThreadPoolExecutor(1) as pool:
            task=pool.submit(match)
            try:
                subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=160,check=True)
            finally:
                stopped.set()
                task.result(timeout=10)
        for cmd in ['audit-trade-fees','audit-wallets','audit-spot-settlements','audit-support']:
            f.cli(cmd)
        case.tearDown()
        print('XLAN browser and Anvil ledger audits passed.')


if __name__=='__main__':
    main()
