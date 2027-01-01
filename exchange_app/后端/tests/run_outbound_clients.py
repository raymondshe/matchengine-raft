"""Browser flows on disposable customer, support and admin device credentials."""
from contextlib import closing
from pathlib import Path
import argparse
import json
import os
import sqlite3
import subprocess

HERE=Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from test_outbound import Outbound,BASE,ROOT

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--direct',action='store_true')
    opts=parser.parse_args()
    case=Outbound()
    try:
        case.setUp()
        f=case.f
        d,k=case.payment('3.25')
        f.api(BASE+'/confirm',case.a,d,k)
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='outbound',drop=not opts.direct,base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=case.account,uid=case.uid,admin=f.staff['平台管理员'],support=f.staff['客服坐席'])
        subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=175,check=True)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT action,amount FROM outbound_rules ORDER BY seq').fetchall()==[
                ('limit',2150000000),('limit',4000000000),('cancel',2150000000),('lock',None)]
            assert db.execute("SELECT COUNT(*) FROM support_cases WHERE kind='outbound'").fetchone()==(1,)
            assert db.execute('SELECT COUNT(*) FROM outbound_events').fetchone()==(1,)
        f.api('/staff/ledger/audit',case.admin,want=401)
        f.api(ROOT,case.a,want=401)
        for check in ['audit-wallets','audit-support','audit-c2c']:
            f.cli(check)
    finally:
        case.doCleanups()

if __name__=='__main__':
    main()
