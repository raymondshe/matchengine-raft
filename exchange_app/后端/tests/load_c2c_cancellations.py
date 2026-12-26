"""Exercise restart recovery of ordinary and negotiated C2C deadlines under matching traffic."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from decimal import Decimal
from urllib.parse import urlencode

from load_c2c_reviews import C2cLoad
from c2c_load_users import enroll
from load_market import stats


def main(group=512):
    clients = 32
    suite = C2cLoad()
    suite.setUpClass()
    try:
        f = suite.f
        merchant, mid, _ = suite.user('cancel-maker')
        buyers=[t for t,_,_ in enroll(suite,group*2,"cancel-load")]
        for token in [*buyers, merchant]:
            f.cmd(token, 'sandbox_fund')
            suite.move(token, 'futures', 500 if token == merchant else 25)
        f.cmd(merchant, 'merchant_apply')
        f.cmd(suite.admin, 'merchant_review', target=mid, required='50', decision='approved', reason='取消与撮合并发联调')
        f.cmd(merchant, 'merchant_pledge', quantity='50')
        rails = ('bank', 'alipay', 'wechat')
        ad = f.cmd(merchant, 'ad', side='sell', price='7.13', minimum='.01', maximum='1', quantity='100', methods=list(rails))['id']

        def place(i):
            return f.cmd(buyers[i%len(buyers)], 'p2p_order', ad=ad, channel=rails[i%3], quantity='.01')['id']

        def ask(i):
            start = time.perf_counter()
            result = f.cmd(buyers[i%len(buyers)], 'p2p_step', id=orders[i], step='cancel', cancelReason='seller_details', expectedOutcome='waiting', unpaid=True)
            return result['request'], (time.perf_counter()-start)*1000

        with ThreadPoolExecutor(24) as pool:
            orders = list(pool.map(place, range(4*group)))
            requests = list(pool.map(ask, range(group,3*group)))
        suite.order(merchant,'sell','1.152','2000',sym='ETH',venue='perp',leverage=5)

        # Advance only the clock fields of this disposable ledger. The trigger must preserve
        # the seller's response window for the third group while the original pay clock runs out.
        f.stop()
        with closing(sqlite3.connect(f.db)) as db, db:
            now = int(time.time()*1000)-100
            db.executemany('UPDATE p2p_orders SET deadline=? WHERE id=?', [(now//1000,o) for o in orders[:3*group]])
            db.executemany('UPDATE c2c_cancellations SET opened_ms=?,due_ms=? WHERE seq=?', [(now-600000,now,r) for r,_ in requests[:group]])
            assert db.execute('SELECT count(*) FROM c2c_pending_deadlines WHERE due_ms<=?',(now,)).fetchone()[0]==2*group

        gate = Barrier(clients+1)
        def traffic(i):
            gate.wait(timeout=20)
            times = []
            for _ in range(12):
                start = time.perf_counter()
                if i%2:
                    result = f.api('/c2c/orders?state=cancel_inbox&limit=12',merchant)
                    assert len(result['items'])==12 and all(r['cancel_id'] and r['state']=='pending' for r in result['items'])
                else:
                    result=suite.order(buyers[i],'buy','.006','2000',sym='ETH',venue='perp',leverage=10)
                    assert result['state']=='filled'
                times.append((time.perf_counter()-start)*1000)
            return times

        start = time.monotonic()
        f.start()
        with closing(sqlite3.connect(f.db)) as db, ThreadPoolExecutor(clients) as pool:
            work = [pool.submit(traffic,i) for i in range(clients)]
            gate.wait(timeout=20)
            suite.wait_for(lambda: db.execute("SELECT count(*) FROM p2p_orders WHERE state IN ('cancelled','expired')").fetchone()[0]==2*group,60)
            drained = time.monotonic()-start
            times = [w.result() for w in work]
            assert dict(db.execute('SELECT state,count(*) FROM p2p_orders GROUP BY state'))=={'cancelled':group,'expired':group,'pending':2*group}
            assert dict(db.execute('SELECT state,count(*) FROM c2c_cancellations GROUP BY state'))=={'automatic':group,'expired':group,'waiting':group}
            assert db.execute('SELECT count(*) FROM c2c_pending_deadlines').fetchone()[0]==2*group
            assert db.execute("SELECT count(*) FROM c2c_cancel_notices WHERE event='automatic'").fetchone()[0]==2*group
            assert db.execute("SELECT count(*) FROM fills WHERE venue='perp'").fetchone()[0]==192
            assert db.execute("SELECT count(*) FROM sandbox_receipts").fetchone()[0]==0
            assert db.execute("SELECT remaining FROM ads WHERE id=?",(ad,)).fetchone()[0]==(100*10**8-2*group*10**6)
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
            for query, index in [
                ("SELECT order_id FROM c2c_pending_deadlines WHERE MAX(due_ms,retry_ms)<=1 ORDER BY MAX(due_ms,retry_ms),order_id LIMIT 32",'c2c_next_deadline'),
                ("SELECT order_id FROM c2c_cancellations WHERE seller='u' AND state='waiting' AND seq<9999 ORDER BY seq DESC LIMIT 51",'c2c_cancel_inbox'),
                ("SELECT bucket FROM c2c_cancellations WHERE buyer='u' AND bucket IN ('buyer','seller') AND ended_ms BETWEEN 1 AND 2",'c2c_cancel_day'),
                ("SELECT bucket FROM c2c_pending_deadlines WHERE taker='u' AND bucket IN ('buyer','seller') AND due_ms BETWEEN 1 AND 2",'c2c_due_quota'),
                ("SELECT seq FROM c2c_cancel_notices WHERE state IN ('queued','sending') AND ready_ms<=1 ORDER BY ready_ms,seq LIMIT 1",'c2c_cancel_mail_due')
            ]:
                plan=str(db.execute('EXPLAIN QUERY PLAN '+query).fetchall())
                assert index in plan and 'TEMP B-TREE' not in plan,plan

        after, inbox = None, []
        while True:
            query = {'state':'cancel_inbox', 'limit':47}
            if after: query['before']=after
            page=f.api('/c2c/orders?'+urlencode(query),merchant)
            inbox.extend(r['id'] for r in page['items'])
            after=page['next']
            if not after:break
        assert len(inbox)==len(set(inbox))==group and set(inbox)==set(orders[2*group:3*group])
        for i,token in enumerate(buyers):
            quota=f.api('/p2p/me?c2c=paged',token)['cancellation']
            assert (quota['buyer'],quota['seller'],quota['restricted'])==((1,0,False) if i<group else (0,1,False))
        report=f.api('/c2c/reconciliation',suite.admin)['summary']
        assert report['cancellationDifferences']==report['mismatches']==0
        assert Decimal(report['orderEscrow'])==Decimal(2*group)/100 and Decimal(report['adStock'])==100-Decimal(2*group)/100
        assert report['expectedHold']==report['fundingHeld']=='100' and report['bond']==report['bondJournal']=='50'
        f.cli('audit-c2c')
        suite.tearDown()
        print(json.dumps(dict(accounts=len(buyers)+1,orders=4*group,seller_requests=2*group,
                              expired=group,automatic=group,protected_response_windows=group,
                              live_ordinary_orders=group,concurrent_clients=clients,perpetual_fills=192,inbox_reads=192,
                              restart_and_drain_seconds=round(drained,3),mismatches=report['mismatches'],
                              request_ms=stats([ms for _,ms in requests]),perpetual_ms=stats(sum(times[::2],[])),inbox_ms=stats(sum(times[1::2],[])))))
    finally:
        suite.doClassCleanups()


if __name__=="__main__":
    from argparse import ArgumentParser
    parser=ArgumentParser(description=__doc__)
    parser.add_argument("--group",type=int,choices=(16,32,64,128,256,512),default=512)
    main(parser.parse_args().group)
