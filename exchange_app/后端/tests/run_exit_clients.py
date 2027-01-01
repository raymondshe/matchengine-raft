"""Isolated ETH long funded by a private EVM chain. Sell into two orders and reconcile all three signed clients."""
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
        owner,uid,account=case.user('margin-close')
        maker,_,_=case.user('margin-book')
        lab.deposit(owner,200)
        address=lab.deposit(maker,500)
        txid=lab.node.send_asset('ETH',address,'1')
        lab.node.finalize()
        f.verify(maker,'ERC20',txid)
        lab.deposit(lab.admin,500)
        f.cmd(lab.admin,'fund_pool',asset='USDT',quantity='500')
        case.move(owner,'margin:ETH',200)
        f.cmd(owner,'borrow',symbol='ETH',asset='USDT',quantity='150')
        case.move(maker,'spot',1,'ETH')
        case.move(maker,'spot',500)
        case.order(maker,'sell','.15',2000)
        assert case.order(owner,'buy','.15',2000,wallet='margin:ETH')['filled']=='0.15'
        f.cmd(lab.admin,'set_trade_fees',venue='spot',symbol='ETH',makerPpm=0,takerPpm=1000,expected='0')
        f.cmd(owner,'set_xlan_mode',mode='earn',expected='0')
        for qty,p in [('.04',2000),('.2',1998)]:
            case.order(maker,'buy',qty,p)
        key,cert=f.path/'tls.key',f.path/'tls.crt'
        subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                        '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        payload=dict(flow='margin-exit',loseExit=True,base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),
                     customer=account,uid=uid,admin=f.staff['平台管理员'],support=f.staff['客服坐席'])
        subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=195,check=True)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM margin_exits WHERE uid=?",(uid,)).fetchone()==(1,)
            assert db.execute("SELECT COUNT(*) FROM support_cases WHERE kind='margin_exit'").fetchone()==(1,)
            assert db.execute("SELECT SUM(principal+interest) FROM loans WHERE uid=?",(uid,)).fetchone()==(0,)
            assert db.execute("SELECT SUM(free+held) FROM wallets WHERE wallet='margin:ETH' AND uid=?",(uid,)).fetchone()==(0,)
            interest=db.execute("SELECT interest_part FROM margin_loan_events WHERE uid=? AND source='exit'",(uid,)).fetchone()[0]
            assert db.execute("SELECT free FROM wallets WHERE uid=? AND asset='USDT' AND wallet='spot'",(uid,)).fetchone()==(19948022000-interest,)
            assert db.execute("SELECT SUM(delta) FROM xlan_settlements WHERE uid=?",(uid,)).fetchone()==(1498900,)
        for cmd in ['audit-wallets','audit-trade-fees','audit-support','audit-isolated-margin','audit-spot-settlements']:
            f.cli(cmd)
        print('Two fills, exact interest, XLAN, spot sweep, private support and five domain audits verified.')


if __name__=='__main__':
    main()
