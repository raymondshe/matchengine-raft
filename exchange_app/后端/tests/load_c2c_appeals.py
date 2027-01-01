"""Exercise paid escrow appeals and perpetual matching on an isolated Rust server."""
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


def main(count=1024):
    clients, agreements, contested = 32, count//8, count//32
    suite = C2cLoad()
    suite.setUpClass()
    try:
        f = suite.f
        merchant, merchant_id, _ = suite.user('appeal-market-maker')
        buyers=[t for t,_,_ in enroll(suite,max(clients,count//2),"appeal-client")]
        for token in [merchant, *buyers]:
            f.cmd(token, 'sandbox_fund')
            suite.move(token, 'futures', 500 if token == merchant else 25)
        f.cmd(merchant, 'merchant_apply')
        f.cmd(suite.admin, 'merchant_review', target=merchant_id, required='50', decision='approved', reason='托管联调')
        f.cmd(merchant, 'merchant_pledge', quantity='50')
        rails = ['alipay','wechat','bank']
        ad = f.cmd(merchant, 'ad', side='sell', price='7', minimum='.01', maximum='1', quantity='100', methods=rails)['id']
        def file(i):
            token = buyers[i % len(buyers)]
            order = f.cmd(token, 'p2p_order', ad=ad, quantity='.01', channel=rails[i%3])['id']
            f.cmd(token, 'sandbox_pay', id=order)
            started = time.perf_counter()
            case = f.cmd(token, 'p2p_step', id=order, step='dispute', issue='release_delay', reason='核对本单到账')['review']
            return order, case, (time.perf_counter()-started)*1000
        with ThreadPoolExecutor(24) as pool:
            cases = list(pool.map(file,range(count)))
            def reply(i):
                order, case, _ = cases[i]
                action = 'agreed' if i < agreements else 'failed'
                f.cmd(merchant, 'c2c_appeal_reply', id=order, review=case, response=action)
            list(pool.map(reply,range(agreements+contested)))

        def queue(token, query):
            ids, before = [], None
            while True:
                params = {**query, 'limit':47}
                if before: params['before'] = before
                page = f.api('/c2c/reviews?'+urlencode(params),token)
                ids.extend(r['seq'] for r in page['items'])
                before = page['next']
                if not before: break
            assert [int(x) for x in ids] == sorted({int(x) for x in ids}, reverse=True)
            return set(ids)
        waiting = {c[1] for c in cases[agreements+contested:]}
        assert queue(merchant,{'mine':'attention'}) == waiting
        assert queue(suite.support,{'lane':'agreement'}) == {c[1] for c in cases[:agreements]}
        suite.order(merchant,'sell','1.152','2000',sym='ETH',venue='perp',leverage=5)
        # Advance only the disposable reply clock. Payment terms and custody journals retain their actual values.
        f.stop()
        with closing(sqlite3.connect(f.db)) as db, db:
            due = int(time.time()*1000)-1
            db.execute("UPDATE c2c_reviews SET reply_due_ms=? WHERE appeal_stage='reply'",(due,))
        started = time.monotonic()
        f.start()
        gate = Barrier(clients+1)
        def traffic(i):
            token = buyers[i]
            gate.wait(timeout=15)
            times=[]
            for _ in range(12):
                at=time.perf_counter()
                if i%2:
                    page=f.api('/c2c/reviews?mine=attention&limit=7',token)
                    assert all(r['party']=='buyer' and r['appeal']['stage']=='agreement' for r in page['items'])
                else:
                    result=suite.order(token,'buy','.006','2000',sym='ETH',venue='perp',leverage=10)
                    assert result['state']=='filled'
                times.append((time.perf_counter()-at)*1000)
            return times
        with closing(sqlite3.connect(f.db)) as db, ThreadPoolExecutor(clients) as pool:
            work=[pool.submit(traffic,i) for i in range(clients)]
            gate.wait(timeout=15)
            suite.wait_for(lambda:db.execute("SELECT count(*) FROM c2c_reviews WHERE handoff='timeout' AND handoff_ms=reply_due_ms").fetchone()[0]==len(waiting),40)
            drain=time.monotonic()-started
            samples=[w.result() for w in work]
            assert db.execute("SELECT COUNT(*) FROM fills WHERE venue='perp'").fetchone()[0]==192
            assert db.execute("SELECT COUNT(*) FROM p2p_orders WHERE state='disputed'").fetchone()[0]==count
            assert not queue(merchant,{'mine':'attention'})
            assert queue(suite.support,{'lane':'staff'})==waiting|{c[1] for c in cases[agreements:agreements+contested]}
            for predicate,index,sort in [
                ("appeal_stage='reply' AND reply_due_ms<=1",'c2c_appeal_deadline','reply_due_ms,seq'),
                ("appeal_stage='reply' AND respondent='client' AND reply_due_ms>0",'c2c_appeal_respondent','seq DESC'),
                ("appeal_stage='agreement' AND opened_by='client'",'c2c_appeal_confirmation','seq DESC'),
                ("appeal_stage='staff'",'c2c_appeal_lane','seq DESC')]:
                query="SELECT seq FROM c2c_reviews INDEXED BY "+index+" WHERE phase='escrow' AND state='open' AND "+predicate+" ORDER BY "+sort+" LIMIT 32"
                plan=str(db.execute('EXPLAIN QUERY PLAN '+query).fetchall())
                assert index in plan and 'TEMP B-TREE' not in plan, plan
            assert 'c2c_appeal_mail_due' in str(db.execute("EXPLAIN QUERY PLAN SELECT seq FROM c2c_appeal_notices WHERE state IN ('queued','sending') AND ready_ms<=1 ORDER BY ready_ms,seq LIMIT 1").fetchall())
        def settle(i):
            order,case,_=cases[i]
            if i<agreements:
                f.cmd(buyers[i%len(buyers)],'c2c_appeal_withdraw',id=order,review=case,restore='paid')
            else:
                f.cmd(suite.admin,'p2p_step',id=order,review=case,step='resolve_refund',reason='核对原路退款')
        with ThreadPoolExecutor(16) as pool:
            list(pool.map(settle,range(agreements+contested)))
        # Each release goes through the actual email challenge and original request key.
        releases=min(16,agreements//2)
        for order,_,_ in cases[:releases]:
            f.release(merchant,order)
        with closing(sqlite3.connect(f.db)) as db:
            assert dict(db.execute('SELECT state,count(*) FROM p2p_orders GROUP BY state'))=={
                'paid':agreements-releases,'filled':releases,'refunded':contested,'disputed':len(waiting)}
            assert db.execute("SELECT count(*) FROM sandbox_receipts WHERE refund_ref IS NOT NULL").fetchone()[0]==contested
            assert db.execute("SELECT count(*) FROM c2c_order_events WHERE action='appeal_withdrawn' AND appeal_review IS NOT NULL").fetchone()[0]==agreements
            assert db.execute('PRAGMA foreign_key_check').fetchall()==[]
        report=f.api('/c2c/reconciliation',suite.admin)['summary']
        assert report['escrowAppeals']==count and report['mismatches']==report['appealDifferences']==0
        assert Decimal(report['orderEscrow'])==Decimal(count-contested-releases)/100
        assert Decimal(report['adStock'])==100-Decimal(count-contested)/100
        assert Decimal(report['expectedHold'])==Decimal(report['fundingHeld'])==100-Decimal(releases)/100
        assert report['bond']==report['bondJournal']=='50'
        f.cli('audit-c2c')
        suite.tearDown()
        print(json.dumps(dict(accounts=len(buyers)+1,paid_appeals=count,agreed=agreements,contested=contested,
                              offline_handoffs=len(waiting),restart_and_drain_seconds=round(drain,3),concurrent_clients=clients,
                              perpetual_fills=192,verified_releases=releases,refunded=contested,ledger_mismatches=report['mismatches'],
                              file_ms=stats([r[2] for r in cases]),perpetual_ms=stats(sum(samples[::2],[])),
                              private_queue_ms=stats(sum(samples[1::2],[])))))
    finally:
        suite.doClassCleanups()


if __name__=="__main__":
    from argparse import ArgumentParser
    parser=ArgumentParser(description=__doc__)
    parser.add_argument("--orders",type=int,choices=(64,128,256,512,1024),default=1024)
    main(parser.parse_args().orders)
