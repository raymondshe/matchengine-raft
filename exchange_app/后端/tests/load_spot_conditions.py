"""Concurrent order lists and site trades on a temporary funded ledger, no external orders."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier

from load_market import stats
from test_order_limits import counts, rules, snapshot
from test_platform import PlatformCase


def main():
    case=PlatformCase()
    case.setUpClass()
    f=case.f
    clients, per_client, due_each, trades_each, readers = 24, 96, 8, 24, 8
    try:
        seller,_,_=case.user('condition-book')
        case.credit(seller,50,native=True);case.move(seller,'spot',50,'ETH')
        def new_buyer(i):
            token,uid,_=case.user('condition-load-'+str(i))
            case.credit(token,5000);case.move(token,'spot',5000)
            return token,uid
        users=[new_buyer(i) for i in range(clients)]
        # Exercise a dense book using an explicit, versioned rule in this disposable service.
        # Each OCO reserves two conditional legs and one order-list slot.
        maximum = counts(200, 2 * per_client, per_client)
        rules(f, case.admin, maximum)
        case.order(seller,'sell','.01',2000);case.order(users[0][0],'buy','.01',2000)
        def setup(i):
            t=users[i][0]
            times=[]
            for n in range(per_client):
                start=time.monotonic()
                row=f.cmd(t,'spot_condition',wallet='spot',symbol='ETH',side='buy',quantity='.005',
                    takeProfit={'execution':'limit','trigger':'1900','price':'1890'},
                    stopLoss={'execution':'limit','trigger':'2050' if n<due_each else '2400','price':'2060' if n<due_each else '2350','timeInForce':'FOK'})
                times.append(1000*(time.monotonic()-start))
                assert row['reserved']==('10.3' if n<due_each else '11.75')
            return times
        with ThreadPoolExecutor(clients) as threads:
            submissions=sum(threads.map(setup,range(clients)),[])
        quota = snapshot(f, users[0][0])
        assert quota['rule']['maximum'] == maximum and quota['available']['algo'] == 0
        excess = f.cmd(users[0][0], 'spot_condition', wallet='spot', symbol='ETH', side='buy', quantity='.005',
                       stopLoss={'execution':'limit','trigger':'2400','price':'2350'}, want=422)
        assert '名额' in excess['error']
        case.order(seller,'sell','4',2000)
        gate=Barrier(clients+readers)
        def run(i):
            gate.wait(timeout=15)
            samples=[]
            for _ in range(trades_each):
                start=time.monotonic()
                if i<clients:
                    assert case.order(users[i][0],'buy','.005',2000)['state']=='filled'
                else:
                    t,uid=users[i-clients]
                    page=f.api('/spot/conditions?wallet=spot&state=active&limit=20',t)
                    assert page['owner']==uid and len(page['items'])==20 and all(x['owner']==uid for x in page['items'])
                samples.append(1000*(time.monotonic()-start))
            return samples
        with ThreadPoolExecutor(clients+readers) as threads:
            groups=list(threads.map(run,range(clients+readers)))
        for o in case.me(seller)['orders']:
            if o['state']=='open':f.cmd(seller,'cancel_order',id=o['id'])
        qty=str((clients*due_each+1)*5/1000)
        case.order(seller,'sell',qty,2050)
        start=time.monotonic()
        case.order(users[0][0],'buy','.005',2050)
        sweep=round(1000*(time.monotonic()-start),2)
        with closing(sqlite3.connect(f.db)) as db:
            plan_counts=dict(db.execute('SELECT state,COUNT(*) FROM spot_plans GROUP BY state'))
            assert plan_counts=={'armed':clients*(per_client-due_each),'filled':clients*due_each}
            assert db.execute("""SELECT COUNT(*), COUNT(DISTINCT p.observed_seq),COUNT(DISTINCT o.id) FROM spot_plans p
               JOIN orders o ON o.id=p.child_id JOIN fills trigger ON trigger.seq=p.observed_seq
               WHERE p.winner='stopLoss' AND p.state='filled' AND p.reserve=0 AND o.state='filled' AND o.remaining=0
               AND trigger.venue='spot' AND trigger.price=p.observed_price AND trigger.price=205000000000""").fetchone()==(clients*due_each,1,clients*due_each)
            assert db.execute("SELECT COUNT(*) FROM (SELECT child_id,LAG(o.seq) OVER (ORDER BY p.seq) prev,o.seq AS child_seq FROM spot_plans p JOIN orders o ON o.id=p.child_id WHERE p.state='filled') WHERE child_seq<=prev").fetchone()==(0,)
            for _,uid in users:
                expected=db.execute("SELECT sum(reserve) FROM spot_plans WHERE uid=?",(uid,)).fetchone()[0]
                assert db.execute("SELECT held FROM wallets WHERE uid=? AND wallet='spot' AND asset='USDT'",(uid,)).fetchone()==(expected,)
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
        case.tearDown()
        print(json.dumps({'clients':clients+readers,'accountMaximum':maximum,'conditions':clients*per_client,'simultaneous_triggered':clients*due_each,
            'regular_fills':clients*trades_each,'private_reads':readers*trades_each,'create':stats(submissions),
            'match':stats(sum(groups[:clients],[])),'read':stats(sum(groups[clients:],[])), 'trigger_transaction_ms':sweep,'ledger_difference':0}))
    finally:
        case.doClassCleanups()

if __name__=='__main__':
    main()
