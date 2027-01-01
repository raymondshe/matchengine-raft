"""Use an isolated sandbox with three signed H5 sessions for the complete small-balance flow."""
from contextlib import closing
from pathlib import Path
import argparse
import json
import os
import sqlite3
import subprocess

HERE=Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from test_small_exchange import Small


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--direct',action='store_true',help='Return the original response normally')
    args=parser.parse_args()
    case=Small()
    try:
        case.prepare(admin_balances=False)
        f=case.f
        case.fund()
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='small',drop=not args.direct,base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=case.creds,uid=case.uid,admin=f.staff['平台管理员'],support=f.staff['客服坐席'])
        subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=265,check=True)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT n,fee,receive FROM small_batches').fetchall()==[(4,90000,4410000)]
            assert db.execute("SELECT COUNT(*) FROM small_legs").fetchone()==(4,)
            assert db.execute("SELECT COUNT(*) FROM convert_fills").fetchone()==(4,)
            assert db.execute("SELECT COUNT(*) FROM support_cases WHERE kind='convert_small'").fetchone()==(1,)
            assert db.execute("SELECT free FROM wallets WHERE uid=? AND wallet='futures' AND asset='BNB'",(case.uid,)).fetchone()==(4410000,)
        for cmd in ['audit-wallets','audit-support','audit-convert']:
            f.cli(cmd)
        case.tearDown()
        print('One batch, four exchanges, 16 entries, one transfer, one support case and all audits verified.')
    finally:
        case.doCleanups()


if __name__=='__main__':
    main()
