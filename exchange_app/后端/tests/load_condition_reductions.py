"""Mixed private reads and retained-priority OCO reductions on an isolated, funded spot book."""
import argparse
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from pathlib import Path
from threading import Barrier
from uuid import uuid4

from fixture import Instance
from load_market import stats
from test_platform import PlatformCase
from test_spot_conditions import leg


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--clients', type=int, choices=(16, 32, 64), default=32)
    parser.add_argument('--rounds', type=int, default=45)
    args = parser.parse_args()
    if not 1 <= args.rounds <= 180:
        parser.error('rounds must be 1–180')
    writers = args.clients // 2
    size = Decimal('0.2')
    decrement = Decimal('0.001')
    leftover = size - args.rounds * decrement
    with Instance() as service:
        case = PlatformCase()
        case.f = service
        seller, _, _ = case.user('reduce-bench-seller')
        seed, _, _ = case.user('reduce-bench-liquidity')
        case.credit(seller, writers + 1, native=True)
        case.move(seller, 'spot', writers + 1, 'ETH')
        case.credit(seed, 100)
        case.move(seed, 'spot', 100)
        case.order(seller, 'sell', '.01', 2000)
        case.order(seed, 'buy', '.01', 2000)
        actors = []
        for i in range(writers):
            token, uid, _ = case.user('reduce-bench-' + str(i))
            case.credit(token, 500)
            case.move(token, 'spot', 500)
            plan = service.cmd(token, 'spot_condition', symbol='ETH', side='buy', wallet='spot',
                               quantity=str(size), takeProfit=leg('maker', 1900), stopLoss=leg('limit', 2100, 2050))
            terms = service.api('/spot/conditions?id=' + plan['id'], token)['items'][0]['reductionTerms']
            actors.append((token, uid, plan, terms))
        archived = 30000
        with closing(sqlite3.connect(service.db)) as db, db:
            db.executemany("""INSERT INTO orders(id,uid,venue,symbol,wallet,side,kind,price,quantity,remaining,reserve,lev,intent,state,created)
                VALUES(?,?,'spot','ETH','spot','buy','limit',180000000000,1000000,1000000,0,1,'open','cancelled',1)""",
                ((str(uuid4()),actors[i % writers][1]) for i in range(archived)))
            path = db.execute('EXPLAIN QUERY PLAN SELECT MAX(seq) FROM spot_condition_reductions WHERE plan=?',
                              (actors[0][2]['id'],)).fetchall()
            assert any('spot_reductions_plan' in row[-1] for row in path), path
            sql = (Path(__file__).resolve().parents[1] / 'src/order_records/private_orders.sql').read_text()
            snapshot = ' '.join(r[-1] for r in db.execute('EXPLAIN QUERY PLAN '+sql, (actors[0][1],)))
            assert all(i in snapshot for i in ('order_cancel_open','orders_owner_seq','INTEGER PRIMARY KEY','spot_plan_maker','spot_plan_child')), snapshot
        gate = Barrier(args.clients + 1)

        def client(i):
            token, uid, plan, terms = actors[i % writers]
            group = 'reduce' if i < writers else ('history', 'condition', 'account', 'history')[i % 4]
            query = '/spot/conditions/' + plan['id'] + '/reductions?limit=3'
            samples = []
            gate.wait(timeout=25)
            for n in range(1, args.rounds + 1):
                start = time.perf_counter()
                if group == 'reduce':
                    quantity = size - n * decrement
                    r = service.cmd(token, 'reduce_spot_condition', id=plan['id'], remaining=str(quantity), expected=terms)
                    assert Decimal(r['remaining']) == quantity and r['released'] == '2.1' and r['orderId'] == plan['makerId']
                    terms = dict(terms, revision=r['revision'], quantity=r['quantity'], remaining=r['remaining'],
                                 orderReserve=format((quantity * 1900).normalize(), 'f'),
                                 conditionReserve=format((quantity * 200).normalize(), 'f'))
                elif group == 'history':
                    page = service.api(query, token)
                    assert page['owner'] == uid and all(r['orderId'] == plan['makerId'] for r in page['items'])
                elif group == 'condition':
                    r = service.api('/spot/conditions?id=' + plan['id'], token)['items'][0]
                    assert r['owner'] == uid and r['makerId'] == plan['makerId'] and r['state'] == 'armed'
                else:
                    data = service.api('/me?positions=paged&c2c=paged&inbox=paged', token)
                    assert data['user']['id'] == uid and len(data['orders']) == 151
                    assert data['orders'][-1]['condition_id'] == plan['id']
                samples.append((time.perf_counter() - start) * 1000)
            return group, samples

        latency = {}
        with ThreadPoolExecutor(args.clients) as pool:
            jobs = [pool.submit(client, i) for i in range(args.clients)]
            gate.wait(timeout=25)
            start = time.perf_counter()
            for job in jobs:
                group, samples = job.result()
                latency.setdefault(group, []).extend(samples)
            elapsed = time.perf_counter() - start
        service.cli('audit-spot-reductions')
        sale = case.order(seller, 'sell', leftover * writers, 1900)
        assert sale['state'] == 'filled'
        with closing(sqlite3.connect(service.db)) as db:
            fills = db.execute('SELECT buy,quantity FROM fills WHERE sell=? ORDER BY seq', (sale['id'],)).fetchall()
            assert fills == [(plan['makerId'], int(leftover * 10**8)) for _, _, plan, _ in actors]
            assert db.execute('SELECT count(*) FROM spot_condition_reductions').fetchone()[0] == args.rounds * writers
            assert db.execute("SELECT count(*) FROM wallets WHERE wallet='spot' AND held<>0").fetchone()[0] == 0
        service.cli('audit-spot-reductions')
        case.tearDown()
        requests = args.clients * args.rounds
        print(json.dumps(dict(clients=args.clients, archivedOrders=archived, requests=requests, seconds=round(elapsed, 2),
                              requestsPerSecond=round(requests/elapsed, 1), reductions=writers * args.rounds,
                              orderedFills=writers, filledETH=str(leftover * writers), mismatches=0,
                              latency={k: stats(v) for k, v in latency.items()})))


if __name__ == '__main__':
    main()
