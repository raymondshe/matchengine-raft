"""Signed mobile, support and admin browser sessions tied to live test orders."""
from contextlib import closing
from pathlib import Path
import argparse
import json
import os
import sqlite3
import subprocess

HERE=Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from test_twap import Timed


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--direct',action='store_true')
    opts=parser.parse_args()
    case=Timed()
    try:
        case.setUp()
        f=case.f
        case.order(case.b,'sell','.02',1990)
        case.order(case.b,'sell','.0201',2000)
        args=dict(venue='perp',sym='SOL',leverage=5)
        case.order(case.b,'sell',1,100,**args)
        case.order(case.a,'buy',1,100,**args)
        lot=f.api('/positions/risk?symbol=SOLUSDT',case.a)['selected']['id']
        case.order(case.b,'buy',1,103,**args,intent='close',contract=lot)
        f.cmd(case.admin,'set_trade_fees',venue='spot',symbol='ETH',makerPpm=500,takerPpm=1000,expected='0')
        f.cmd(case.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=200,takerPpm=500,expected='0')
        f.cmd(case.a,'set_xlan_mode',expected='0',mode='earn')
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='twap',drop=not opts.direct,base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=case.creds,uid=case.uid,admin=f.staff['平台管理员'],support=f.staff['客服坐席'],lot=lot)
        subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=210,check=True)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT market.state FROM twap_plans market ORDER BY seq").fetchall()==[('filled',),('cancelled',),('stopped',),('filled',)]
            assert db.execute("SELECT COUNT(*) FROM support_cases WHERE kind='twap'").fetchone()==(1,)
            assert db.execute("SELECT COUNT(DISTINCT child) FROM twap_events WHERE child IS NOT NULL").fetchone()==(4,)
            assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='spot' AND asset='USDT'",(case.uid,)).fetchone()==(22000000000,0)
            assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='spot' AND asset='ETH'",(case.uid,)).fetchone()==(4005990,0)
            assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='futures' AND asset='USDT'",(case.uid,)).fetchone()==(25294850000,0)
        for check in ['audit-wallets','audit-support','audit-trade-fees','audit-order-limits','audit-perp-closes']:f.cli(check)
        print('80 USDT buy charged trading fees. 1 SOL closed, gross PnL 3 USDT, 0.0515 USDT closing commissions. No residual order holds.')
    finally:
        case.doCleanups()

if __name__=='__main__':main()
