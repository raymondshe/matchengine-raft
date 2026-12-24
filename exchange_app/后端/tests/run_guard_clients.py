"""Signed guard UI with private-chain collateral, isolated marks and staff receipts."""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import threading

HERE=Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from run_insurance_settlements import FundedExchange


def main():
    with ExitStack() as stack:
        lab=FundedExchange(stack)
        f=lab.f
        a,uid,customer=lab.trader('guard-long',200)
        b,_,_=lab.trader('guard-short',200)
        lab.order(a,'buy',1,100)
        lab.order(b,'sell',1,100)
        lot=f.api('/positions/risk?symbol=SOLUSDT',a)['selected']['id']
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        signal=f.path/'guard-stage'
        done=threading.Event()

        def quote():
            while not done.wait(.08):
                stage=signal.read_text() if signal.is_file() else ''
                price={'warn':90.75,'rescue':90.3}.get(stage)
                if price:
                    f.perp_prices['SOL']=f.index_prices['SOL']=price
        payload=dict(flow='position-guard',signal=str(signal),base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=customer,uid=uid,lot=lot,admin=f.staff['平台管理员'],support=f.staff['客服坐席'])
        worker=threading.Thread(target=quote,daemon=True)
        worker.start()
        try:
            subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=200,check=True)
        finally:
            done.set()
            worker.join()
        assert f.api('/positions/margin?contract='+lot,b)['margin']=='10'
        assert not f.api('/positions/guard/history',b)['items']
        for cmd in ['audit-wallets','audit-insurance','audit-support','audit-funding','audit-perp-closes']:
            f.cli(cmd)
        print('Signed browser, private chain collateral and independent audits passed.')


if __name__=='__main__':
    main()
