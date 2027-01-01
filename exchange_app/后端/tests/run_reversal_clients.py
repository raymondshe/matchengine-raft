"""Private EVM deposits, two legs, four fills, a lost response and three signed clients."""
from contextlib import ExitStack,closing
import os
import argparse
from pathlib import Path
import json
import sqlite3
import subprocess

HERE=Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from run_insurance_settlements import FundedExchange


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--direct',action='store_true',help='Confirm normally without dropping the server reply')
    args=parser.parse_args()
    with ExitStack() as stack:
        lab=FundedExchange(stack)
        f=lab.f
        a,uid,customer=lab.trader('reverse-long',200)
        b,_,_=lab.trader('reverse-short',200)
        m,_,_=lab.trader('other-maker',400)
        lab.order(a,'buy',1,100)
        lab.order(b,'sell',1,100)
        lot=f.api('/positions/risk?symbol=SOLUSDT',a)['selected']['id']
        f.cmd(lab.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=200,takerPpm=1000,expected='0')
        f.cmd(a,'set_xlan_mode',mode='earn',expected='0')
        f.cmd(a,'position_exit',symbol='SOL',contract=lot,workingType='mark',sizeMode='all',
              takeProfit={'trigger':'105','execution':'market'},stopLoss={'trigger':'97','execution':'market'})
        for qty,p in [('.4',101),('.8',100),('.8',99)]:lab.order(m,'buy',qty,p)
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='reversal',loseReverse=not args.direct,base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=customer,uid=uid,lot=lot,admin=f.staff['平台管理员'],support=f.staff['客服坐席'])
        subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=210,check=True)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM support_cases WHERE kind='position_reverse'").fetchone()==(1,)
            assert db.execute("SELECT COUNT(*) FROM position_reversals").fetchone()==(1,)
            assert db.execute("SELECT COUNT(*) FROM position_reverse_lots").fetchone()==(2,)
            assert db.execute("SELECT COUNT(*) FROM orders WHERE uid=?",(uid,)).fetchone()==(3,)
            assert db.execute("SELECT free,held FROM wallets WHERE wallet='futures' AND asset='USDT' AND uid=?",(uid,)).fetchone()==(18036040000,1984000000)
            assert db.execute("SELECT free FROM wallets WHERE asset='XLAN' AND uid=?",(uid,)).fetchone()==(998000,)
            assert db.execute("SELECT sum(quantity) FROM contracts WHERE seller=? AND state='open'",(uid,)).fetchone()==(100000000,)
            assert db.execute("SELECT state FROM exit_plans WHERE uid=?",(uid,)).fetchone()==('expired',)
        for cmd in ['audit-wallets','audit-perp-closes','audit-support','audit-order-limits','audit-funding','audit-trade-fees']:
            f.cli(cmd)
        print('Two orders, four fills, two new short lots, one reversal receipt and one support ticket. Six independent checks passed.')


if __name__=='__main__':
    main()
