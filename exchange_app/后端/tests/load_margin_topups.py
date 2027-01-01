"""Two risk workers compete for authenticated spot balances as funded margin accounts cross two price levels."""
import json,sqlite3,time,uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack,closing
from decimal import Decimal
from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service


def main(clients=32):
    with ExitStack() as stack:
        e=FundedExchange(stack,capacity=clients+3)
        c,f=e.case,e.f
        pool_address=e.deposit(e.admin,10)
        tx=e.node.send_asset('ETH',pool_address,'1.1');e.node.finalize();f.verify(e.admin,'ERC20',tx)
        f.cmd(e.admin,'fund_pool',asset='ETH',quantity='1')
        users=[]
        for i in range(clients):
            token,uid,_=c.user('auto-margin-'+str(i))
            e.deposit(token,200)
            c.move(token,'spot',80);c.move(token,'margin:ETH',120)
            f.cmd(token,'borrow',symbol='ETH',asset='ETH',quantity='.03')
            c.move(token,'funding','.03','ETH',source='margin:ETH')
            users.append((token,uid))
        peer=stack.enter_context(second_service(f))
        def enable(i):
            options=dict(nonce=uuid.uuid4().hex,symbol='ETH',enabled=True,ruleRevision='1',expectedRevision='0')
            t=users[i][0]
            one=f.cmd(t,'margin_auto_topup',**options)
            assert peer.cmd(t,'margin_auto_topup',**options)==one
        enabled=clients*3//4
        with ThreadPoolExecutor(clients) as pool:list(pool.map(enable,range(enabled)))
        latencies=[]
        for round_no,price in enumerate((3400,4400),1):
            f.prices['ETH']=price
            def read(i):
                start=time.monotonic();t=users[i][0]
                page=(f if i%2 else peer).api('/margin/topups?symbol=ETH',t)
                return i,len(page['items']),1000*(time.monotonic()-start)
            deadline=time.monotonic()+36
            while True:
                with ThreadPoolExecutor(clients) as pool:rows=list(pool.map(read,range(clients)))
                latencies.extend(r[2] for r in rows)
                if all(n==(round_no if i<enabled else 0) for i,n,_ in rows):break
                assert time.monotonic()<deadline,rows
                time.sleep(.18)
            for i,(token,_) in enumerate(users):
                events=f.api('/margin/topups?symbol=ETH',token)['items']
                assert all(r['status']=='applied' and r['basePaid']=='0' for r in events)
                paid=sum((Decimal(r['quotePaid']) for r in events),Decimal(0))
                assert c.wallet(token,'spot')==80-paid
                assert c.wallet(token,'margin:ETH')==120+paid
                assert c.wallet(token,'funding','ETH')==Decimal('.03')
        r=f.api('/margin/topups/audit',e.admin)
        assert (r['mismatches'],r['applied'],r['insufficient'],r['policies'])==(0,2*enabled,0,enabled)
        with closing(sqlite3.connect(f.db)) as db:
            n=db.execute("SELECT count(*) FROM movements WHERE reason IN('逐仓自动补仓划出','逐仓自动补仓划入')").fetchone()[0]
            assert n==4*enabled
        f.cli('audit-wallets');c.tearDown()
        print(json.dumps({'servers':2,'customers':clients,'enabled':enabled,'unsubscribed':clients-enabled,'priceCrossings':2,
            'successfulTransfers':r['applied'],'ledgerEntries':n,'privateQueries':len(latencies),'readLatency':stats(latencies),'mismatches':0}))
if __name__=='__main__':main()
