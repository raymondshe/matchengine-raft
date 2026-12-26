"""UI integration against real matches. Re-date only the disposable ledger for calendar coverage."""
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import time

HERE=Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from test_futures_pnl import FuturesPnl


def main():
    case=FuturesPnl()
    try:
        case.setUp()
        f=case.f
        case.fund()
        # Place completed fills on preceding days, preserving posting order, free and held.
        with closing(sqlite3.connect(f.db)) as db:
            lo=0
            base=int(time.time())
            for days,price in enumerate([103,98,102,104,99,101,97,103,101][::-1],1):
                case.trade(exit=price)
                with db:
                    db.execute("UPDATE movements SET created=? WHERE seq>?",(base-(10-days)*86400,lo))
                    lo=db.execute('SELECT max(seq) FROM movements').fetchone()[0]
        for px in (102,99,103,101):case.trade(exit=px)
        case.move(case.a,'futures','0.05','BNB')
        f.cmd(case.a,'set_perp_bnb_fee',enabled=True,expected='0')
        case.trade(exit=103)
        pnl=case.report()
        assert pnl['totals']['closing']==str(case.wallet(case.a,'futures'))
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='pnl',base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=case.creds,uid=case.uid,admin=f.staff['平台管理员'],support=f.staff['客服坐席'],
                     income=pnl['totals']['pnl'],commission=pnl['totals']['commission'],close=pnl['totals']['closing'])
        subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=200,check=True)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM support_cases WHERE kind='futures_income'").fetchone()==(1,)
            assert db.execute('SELECT COUNT(*) FROM fills').fetchone()==(28,)
        for cmd in ['audit-wallets','audit-support','audit-perp-closes','audit-trade-fees']:f.cli(cmd)
        case.tearDown()
        print('28 matched executions, 10 days, 2 currencies and one accepted helpdesk case reconciled.')
    finally:
        case.doCleanups()


if __name__=='__main__':main()
