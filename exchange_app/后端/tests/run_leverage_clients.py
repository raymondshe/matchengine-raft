"""Signed position-leverage UI with deposited private-chain funds and paired orders."""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess

HERE=Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from run_insurance_settlements import FundedExchange


def main():
    with ExitStack() as stack:
        lab=FundedExchange(stack)
        case,f=lab.case,lab.f
        a,uid,customer=lab.trader('leverage-long',200)
        b,_,_=lab.trader('leverage-short',200)
        lab.order(a,'buy',1,100)
        lab.order(b,'sell',1,100)
        lot=f.api('/positions/risk?symbol=SOLUSDT',a)['selected']['id']
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='position-leverage',base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=customer,uid=uid,lot=lot,admin=f.staff['平台管理员'],support=f.staff['客服坐席'])
        subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=180,check=True)
        assert f.api('/positions/margin?contract='+lot,b)['leverage']==10
        for cmd in ['audit-wallets','audit-support','audit-funding','audit-perp-closes']:
            f.cli(cmd)
        print('Signed browser, private chain collateral and independent audits passed.')


if __name__=='__main__':
    main()
