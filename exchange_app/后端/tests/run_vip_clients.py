"""Exercise private VIP progress/receipt, agent claim and staff control on a private EVM ledger."""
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
        f,case=lab.f,lab.case
        buyer,uid,account=case.user('vip-customer')
        maker,_,_=case.user('vip-book')
        lab.deposit(buyer,1500)
        address=lab.deposit(maker,25)
        txid=lab.node.send_asset('ETH',address,'1')
        lab.node.finalize()
        f.verify(maker,'ERC20',txid)
        case.move(buyer,'spot',1500)
        case.move(maker,'spot',1,'ETH')
        f.cmd(lab.admin,'set_trade_fees',venue='spot',symbol='ETH',makerPpm=500,takerPpm=1000,expected='0')
        f.cmd(lab.admin,'set_vip_program',active=True,version=1,expected='0')
        f.cmd(buyer,'set_xlan_mode',mode='earn',expected='0')
        case.wait_for(lambda:(f.api('/market?venue=spot&symbol=ETH')['mark'] or {}).get('fresh'))
        for n in ['.5','.1']:case.order(maker,'sell',n,2000)
        order=case.order(buyer,'buy','.6',2000)['id']
        row=f.api('/fees/vip',buyer)['items'][0]
        assert row['order']==order and row['amount']=='0.000005' and row['movement']
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='vip',base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=account,uid=uid,record=row,admin=f.staff['平台管理员'],support=f.staff['客服坐席'])
        subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=195,check=True)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM support_cases WHERE kind='vip'").fetchone()==(1,)
            assert db.execute("SELECT active FROM vip_policies ORDER BY seq").fetchall()==[(1,),(0,),(1,)]
            assert db.execute("SELECT free FROM wallets WHERE uid=? AND wallet='funding' AND asset='ETH'",(uid,)).fetchone()==(0,)
            assert db.execute("SELECT free FROM wallets WHERE uid=? AND wallet='spot' AND asset='ETH'",(uid,)).fetchone()==(59940500,)
            assert db.execute("SELECT free_delta FROM movements WHERE uid=? AND reason='VIP成交返费'",(uid,)).fetchall()==[(500,)]
        for cmd in ['audit-wallets','audit-trade-fees','audit-support','audit-spot-settlements']:
            f.cli(cmd)
        print('Two fills, one VIP credit, customer and agent linked to the same support receipt. Reconciled after pause and resume.')

if __name__=='__main__':
    main()
