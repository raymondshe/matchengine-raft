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
from test_grid import Grid
from concurrent.futures import ThreadPoolExecutor
from threading import Event


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--direct',action='store_true')
    opts=parser.parse_args()
    case=Grid()
    try:
        case.setUp()
        f=case.f
        f.cmd(case.admin,'set_trade_fees',venue='spot',symbol='ETH',makerPpm=500,takerPpm=1000,expected='0')
        f.cmd(case.a,'set_xlan_mode',expected='0',mode='earn')
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='grid',drop=not opts.direct,base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=case.creds,uid=case.uid,admin=f.staff['平台管理员'],support=f.staff['客服坐席'],path=str(f.path))

        done=Event()
        def counterpart():
            for name,side,size,price in [('partial','sell','.005',1900),('finish','sell','.0051',1900),('sell','buy','.01',2000)]:
                while not (f.path/name).exists():
                    if done.wait(.05):return
                case.order(case.b,side,size,price)
        with ThreadPoolExecutor(1) as pool:
            other=pool.submit(counterpart)
            try:
                subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=210,check=True)
            finally:
                done.set()
                other.result()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT state,cancelled FROM spot_grids ORDER BY seq").fetchall()==[('stopped',3)]
            assert db.execute("SELECT COUNT(*) FROM support_cases WHERE kind='spot_grid'").fetchone()==(1,)
            assert db.execute("SELECT COUNT(DISTINCT child) FROM spot_grid_legs").fetchone()==(6,)
            assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='spot' AND asset='USDT'",(case.uid,)).fetchone()==(30080000000,0)
            assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='spot' AND asset='ETH'",(case.uid,)).fetchone()==(10009495,0)
        # Browser device approval retired the original fixture sessions.
        f.api('/staff/ledger/audit',case.admin,want=401)
        f.api('/orders/grid',case.a,want=401)
        for check in ['audit-wallets','audit-support','audit-trade-fees','audit-order-limits','audit-spot-settlements']:
            f.cli(check)
        print('Grid: one completed round, paid original fees, net +0.8 USDT +0.00009495 ETH. No residual holds.')
    finally:
        case.doCleanups()

if __name__=='__main__':main()
