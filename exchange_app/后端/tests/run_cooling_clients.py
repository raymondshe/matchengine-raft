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
from test_trade_cooling import Breaks


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--direct',action='store_true')
    parser.add_argument('--resend',action='store_true',help='wait for the normal login resend interval and test old mail rejection')
    opts=parser.parse_args()
    case=Breaks()
    try:
        case.setUp()
        f=case.f
        case.prepare()
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='cooling',drop=not opts.direct,resend=opts.resend,base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=case.creds,uid=case.uid,admin=f.staff['平台管理员'],support=f.staff['客服坐席'],parent=case.parent,
                     sell=case.sell,closing=case.closing,waiting=case.waiting)
        subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=210,check=True)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT market,days,released FROM trade_cooling ORDER BY seq").fetchall()==[('futures',7,4180000000),('margin',3,0)]
            assert db.execute("SELECT COUNT(*) FROM support_cases WHERE kind='trade_cooling'").fetchone()==(1,)
            assert db.execute("SELECT subject FROM trade_cooling_items").fetchall()
            assert db.execute("SELECT state FROM orders WHERE id=?",(case.closing,)).fetchone()==('open',)
            assert db.execute("SELECT state FROM perp_entry_exits WHERE order_id=?",(case.parent,)).fetchone()==('armed',)
            assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='futures' AND asset='USDT'",(case.uid,)).fetchone()==(28000000000,2000000000)
        for check in ['audit-wallets','audit-support','audit-perp-conditions','audit-order-limits','audit-perp-closes']:f.cli(check)
        print('Two active limits. 2 open orders and 1 entry condition cancelled. 41.8 USDT released. TP/SL, position, reducing order intact.')
    finally:
        case.doCleanups()


if __name__=='__main__':main()
