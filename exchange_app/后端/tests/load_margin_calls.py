"""Exercise private alerts, socket negotiation and read acknowledgements across two Rust processes."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack,closing
from decimal import Decimal
import json
import sqlite3
import time
import uuid

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_account_stream import PrivateSocket,SNAPSHOT
from test_c2c_incoming import second_service


def main(clients=32):
    with ExitStack() as stack:
        e=FundedExchange(stack,capacity=clients+4);f,c=e.f,e.case
        pool_addr=e.deposit(e.admin,10)
        tx=e.node.send_asset('ETH',pool_addr,'1.1');e.node.finalize();f.verify(e.admin,'ERC20',tx)
        f.cmd(e.admin,'fund_pool',asset='ETH',quantity='1')
        peer=stack.enter_context(second_service(f));users=[]
        for i in range(clients):
            token,uid,_=c.user('alert-load-'+str(i));e.deposit(token,200)
            c.move(token,'margin:ETH',120);f.cmd(token,'borrow',symbol='ETH',asset='ETH',quantity='.03');c.move(token,'funding','.03','ETH',source='margin:ETH')
            if i<clients*3//4:f.cmd(token,'margin_call_settings',symbol='ETH',thresholdPercent=135,repeatHours=1,expectedRevision='0')
            server=f if i%2 else peer
            cursor=server.api(SNAPSHOT+'&riskStream=1',token)['accountStream']['cursor']
            ws=stack.enter_context(closing(PrivateSocket(server)))
            assert ws.subscribe(ws.proof(server,token),cursor)['event']=='ready'
            users.append((token,uid,server,ws))
        latency=[];deliveries=0
        customized=clients*3//4
        for price,expected,notify in [
            (3100,[int(i<customized) for i in range(clients)],range(customized)),
            (3400,[1]*clients,range(customized,clients)),
            (2000,[1]*clients,[]),
            (3100,[1+int(i<customized) for i in range(clients)],range(customized))]:
            f.prices['ETH']=price
            def read(i):
                t,uid,server,_=users[i];start=time.monotonic();result=server.api('/margin/calls?symbol=ETH',t)
                assert result['owner']==uid and all(n['owner']==uid and n['symbol']=='ETH' for n in result['items'])
                return len(result['items']),all(n['outcome']=='recovered' for n in result['items']),1000*(time.monotonic()-start)
            end=time.monotonic()+40
            with ThreadPoolExecutor(clients) as pool:
                while True:
                    rows=list(pool.map(read,range(clients)));latency.extend(q[2] for q in rows)
                    if all(q[0]==n and (price!=2000 or q[1]) for q,n in zip(rows,expected)):break
                    assert time.monotonic()<end,(price,expected,rows)
                    time.sleep(.18)
            for i in notify:
                _,uid,_,ws=users[i];msg=ws.next('update')
                assert msg['owner']==uid and msg['marginCallUnread'] and 'wallets' not in msg and 'executions' not in msg
                deliveries+=1
        def acknowledge(user):
            token,uid,server,ws=user
            record=server.api('/margin/calls',token)['items'][0]
            args=dict(id=record['id'],through=True,nonce=uuid.uuid4().hex)
            result=server.cmd(token,'read_margin_call',**args)
            assert result==peer.cmd(token,'read_margin_call',**args)
            assert ws.next('update')['marginCallUnread'] is False
            assert c.wallet(token,'funding')==80 and c.wallet(token,'margin:ETH')==120 and c.wallet(token,'funding','ETH')==Decimal('.03')
        with ThreadPoolExecutor(clients) as pool:list(pool.map(acknowledge,users))
        report=f.api('/margin/calls/audit',e.admin);expected=clients+customized
        assert report['events']==report['cycles']==expected==deliveries and report['mismatches']==0
        def receipts():
            with closing(sqlite3.connect(f.db)) as db:
                return db.execute("SELECT count(*) FROM margin_call_delivery WHERE state='sent'").fetchone()[0]
        c.wait_for(lambda:receipts()==expected)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT count(*) FROM margin_call_debt_checks').fetchone()[0]==2*expected
            assert db.execute('SELECT count(*) FROM margin_topups').fetchone()[0]==0
        f.cli('audit-wallets');c.tearDown()
        print(json.dumps({'customers':clients,'servers':2,'subscribers':clients,'privateNotifications':deliveries,'acknowledgedAccounts':clients,
            'deliveredEmails':receipts(),'privateReads':len(latency),'read':stats(latency),'financialTransfers':0,'mismatches':0}))


if __name__=='__main__':main()
