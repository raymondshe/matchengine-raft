"""Exercise HTTP margin changes and simultaneous perpetual matches on a disposable local ledger."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from urllib.parse import urlencode

from load_market import stats
from test_platform import PlatformCase


class MarginLoad(PlatformCase):
    sandbox = True


def main():
    case = MarginLoad()
    case.setUpClass()
    f = case.f
    clients, per_client, other_traders = 32, 16, 8
    try:
        def fund(label):
            t, uid, _ = case.user(label)
            f.cmd(t, 'sandbox_fund')
            case.move(t, 'futures', 900)
            return t, uid

        maker, _ = fund('margin-book')
        users = [fund('margin-client-'+str(i)) for i in range(clients)]
        for group, side, opposite in [(users[:16],'buy','sell'),(users[16:],'sell','buy')]:
            case.order(maker,opposite,'1.536','2000',venue='perp',leverage=10)
            def open_lots(account):
                for _ in range(per_client):
                    assert case.order(account[0],side,'0.006','2000',venue='perp',leverage=10)['state']=='filled'
            with ThreadPoolExecutor(len(group)) as pool:
                list(pool.map(open_lots,group))
        lots = [f.api('/positions/risk?symbol=ETHUSDT&limit=32',t)['positions'] for t,_ in users]
        assert all(len(items)==per_client for items in lots)
        case.order(maker,'sell','9.6','100',venue='perp',sym='SOL',leverage=10)
        gate = Barrier(clients+other_traders+1)

        def collateral(i):
            token, uid = users[i]
            commits, quotes = [], []
            gate.wait(timeout=15)
            for idx, lot in enumerate(lots[i]):
                for direction in ['add','remove']:
                    at = time.monotonic()
                    p=f.api('/positions/margin?'+urlencode(dict(contract=lot['id'],direction=direction,amount='.12500001')),token)
                    quotes.append(1000*(time.monotonic()-at))
                    assert p['owner']==uid and p['leverage']==10
                    plan=p['proposal']; tag=plan['quote']
                    fields=dict(contract=lot['id'], direction=direction,amount=plan['amount'],quote=tag)
                    at=time.monotonic()
                    receipt=f.cmd(token,'position_margin',nonce=tag,**fields)
                    commits.append(1000*(time.monotonic()-at))
                    assert receipt['marginAfter']==('1.32500001' if direction=='add' else '1.2')
                    if idx%5==0:
                        found=f.api('/positions/margin/receipt',token,data=dict(contract=lot['id'],quote=tag))
                        assert found['item']['id']==receipt['id']
                        assert f.cmd(token,'position_margin',nonce=tag,**fields)==receipt
            return quotes, commits

        def fills(i):
            token=users[i][0]
            timings=[]
            gate.wait(timeout=15)
            for _ in range(24):
                at=time.monotonic()
                ack=case.order(token,'buy','.05','100',venue='perp',sym='SOL',leverage=5)
                assert ack['state']=='filled'
                timings.append(1000*(time.monotonic()-at))
            return timings

        with ThreadPoolExecutor(clients+other_traders) as pool:
            changes=[pool.submit(collateral,i) for i in range(clients)]
            trades=[pool.submit(fills,i) for i in range(other_traders)]
            start=time.monotonic(); gate.wait()
            metrics=[x.result() for x in changes]
            trade_times=[v for x in trades for v in x.result()]
            elapsed=time.monotonic()-start
        seen=set()
        before=''
        while True:
            page=f.api('/positions/margin/history?scope=platform&limit=80'+('&before='+before if before else ''),case.admin)
            for item in page['items']:
                assert item['seq'] not in seen and item['amount']=='0.12500001'
                seen.add(item['seq'])
            before=page['next']
            if not before: break
        expected=clients*per_client*2
        assert len(seen)==expected
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT count(*) FROM position_margin_changes').fetchone()[0]==expected
            assert db.execute("SELECT count(*) FROM position_margin_changes p JOIN movements m ON m.ref=p.ref AND m.uid=p.uid AND m.wallet='futures' AND m.asset='USDT' AND m.held_delta=p.margin_after-p.margin_before AND m.free_delta=-m.held_delta AND m.free_after=p.free_after").fetchone()[0]==expected
            assert db.execute("SELECT count(*) FROM contracts WHERE state='open' AND symbol='ETH' AND (long_margin<>120000000 OR short_margin<>120000000)").fetchone()[0]==0
            assert db.execute("SELECT count(*) FROM fills WHERE venue='perp' AND symbol='SOL'").fetchone()[0]==192
            assert not db.execute("""
                WITH claims(uid,n) AS (
                  SELECT buyer,long_margin FROM contracts WHERE state='open'
                  UNION ALL SELECT seller,short_margin FROM contracts WHERE state='open'
                  UNION ALL SELECT uid,reserve FROM orders WHERE venue='perp' AND state='open'
                ), frozen AS (SELECT uid,sum(n) n FROM claims GROUP BY uid)
                SELECT w.uid FROM wallets w LEFT JOIN frozen ON w.uid=frozen.uid
                WHERE w.wallet='futures' AND w.asset='USDT' AND w.held<>COALESCE(frozen.n,0)
                UNION ALL SELECT f.uid FROM frozen f WHERE f.n>0 AND NOT EXISTS (
                  SELECT 1 FROM wallets w WHERE w.uid=f.uid AND w.wallet='futures' AND w.asset='USDT')
            """).fetchall()
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
        case.tearDown()
        print(json.dumps({'accounts':clients+1,'concurrent_clients':clients+other_traders,'adjusted_lots':clients*per_client,'adjustments':expected,
              'simultaneous_fills':len(trade_times),'wall_seconds':round(elapsed,3),
              'quote_ms':stats([t for group,_ in metrics for t in group]),'adjust_ms':stats([t for _,group in metrics for t in group]),
              'perpetual_fill_ms':stats(trade_times),'accounting_differences':0}))
    finally:
        case.doClassCleanups()


if __name__=='__main__':
    main()
