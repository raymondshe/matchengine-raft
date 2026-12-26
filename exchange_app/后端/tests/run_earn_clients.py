"""Use real pages and the isolated grants over the signed TLS browser harness."""
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess

HERE=Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from fixture import Instance

def main():
    with Instance(sandbox=True) as f:
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='earn',base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     admin=f.staff['平台管理员'],support=f.staff['客服坐席'])
        subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=140,check=True)
        with closing(sqlite3.connect(f.db)) as db:
            ops=[r[0] for r in db.execute('SELECT op FROM earn_events ORDER BY seq')]
            assert ops==['publish','subscribe','collect','pause','redeem','resume','redeem'], ops
            assert db.execute("SELECT count(*) FROM support_cases WHERE kind='earn'").fetchone()==(1,)
            wallet=dict(db.execute("SELECT wallet,free FROM wallets JOIN users ON users.id=wallets.uid WHERE role='customer' AND uid<>'@reserve' AND asset='USDT'"))
            principal,paid=db.execute("SELECT principal,paid FROM earn_products").fetchone()
            assert principal==wallet['earn']==0 and paid>0
            assert wallet['spot']==12512345678+paid and wallet['funding']==87487654322, wallet
        f.cli("audit-wallets")
        f.cli("audit-support")
        print("Verified all seven changes, customer principal and spot rewards, customer support and wallet reconciliation.")

if __name__=='__main__':
    main()
