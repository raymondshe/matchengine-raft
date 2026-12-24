"""A private-chain-funded USDT reward for XLAN held after a matched perpetual fill."""
from contextlib import ExitStack, closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess

HERE=Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from run_insurance_settlements import FundedExchange


def main():
    with ExitStack() as stack:
        lab=FundedExchange(stack)
        f=lab.f
        a,uid,customer=lab.trader('drop-long',200)
        b,_,_=lab.trader('drop-short',200)
        lab.deposit(lab.admin,100)
        f.cmd(lab.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=500,takerPpm=1000,expected='0')
        for t in [a,b]:
            f.cmd(t,'set_xlan_mode',mode='earn',expected='0')
        lab.order(a,'buy',1,100)
        lab.order(b,'sell',1,100)
        first=f.api('/fees/xlan',a)['items'][0]
        assert first['delta']=='0.0025'
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='xlan-drop',loseDistribution=True,base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=customer,uid=uid,source=first['id'],admin=f.staff['平台管理员'],support=f.staff['客服坐席'])
        subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=205,check=True)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT done,paid FROM xlan_drops').fetchall()==[(2,10**9)]
            assert db.execute("SELECT COUNT(*) FROM support_cases WHERE kind='xlan_drop'").fetchone()==(1,)
            rows=dict(db.execute("SELECT wallet,free FROM wallets WHERE uid=? AND asset='USDT'",(uid,)))
            assert rows['spot']==233333333 and rows['funding']==100000000,rows
        assert f.api('/xlan/drops/receipts',b)['items'][0]['amount']=='6.66666667'
        for cmd in ['audit-wallets','audit-trade-fees','audit-support','audit-funding','audit-perp-closes']:
            f.cli(cmd)
        print('One signed reward snapshot, two spot credits, one USDT transferred and all domain audits passed.')


if __name__=='__main__':
    main()
