"""Track real prints on shared callback bands, then fan out across two funded HTTP workers."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import json
import sqlite3
import time
import uuid

from fixture import Instance
from load_market import stats
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_order_limits import counts, rules
from test_platform import PlatformCase
from test_spot_pegs import terms
from test_spot_trailing import trail


def run(total, clients, advances):
    case = PlatformCase()
    owners = 24
    amount = Decimal('.004')
    deltas = (100, 125, 150, 200, 250)
    with Instance() as f, second_service(f) as peer:
        case.f = f
        admin = f.api('/login', data=f.staff['平台管理员'])['token']
        rules(f, admin, counts(200, max(5, total // owners), 20))
        book, _, _ = case.user('trailing-liquidity')
        driver, _, _ = case.user('trailing-tape')
        capital = total * amount * 2000 + 100
        for token, value in [(book, capital), (driver, 1000)]:
            case.credit(token, value)
            case.move(token, 'spot', value)
        case.credit(book, 2, native=True)
        case.move(book, 'spot', 2, 'ETH')

        def trade(price):
            case.order(book, 'sell', '.003', price)
            return case.order(driver, 'buy', '.003', price)['id']

        trade(2000)
        sellers = []
        for i in range(owners):
            tok, _, _ = case.user('trail-load-' + str(i))
            case.credit(tok, 1, native=True)
            case.move(tok, 'spot', 1, 'ETH')
            sellers.append(tok)

        def register(i):
            actor = sellers[i % owners]
            key = 'takeProfit' if i % 2 else 'stopLoss'
            leg = trail(
                deltas[i % len(deltas)],
                price='1900' if i % 3 else None,
                gate=2010 if i % 2 else None,
                timeInForce='IOC',
                **({} if i % 3 else terms()),
            )
            nonce = uuid.uuid4().hex
            data = dict(symbol='ETH', wallet='spot', side='sell', quantity=str(amount), **{key: leg})
            a, b = (f, peer) if i % 2 else (peer, f)
            before = time.perf_counter()
            acked = a.cmd(actor, 'spot_trailing_condition', nonce=nonce, **data)
            ms = (time.perf_counter() - before) * 1000
            if i % 2 == 0:
                assert b.cmd(actor, 'spot_trailing_condition', nonce=nonce, **data) == acked
            return acked['id'], actor, key, ms

        begin = time.perf_counter()
        with ThreadPoolExecutor(clients) as pool:
            plans = list(pool.map(register, range(total)))
        registration = time.perf_counter() - begin
        assert len({r[0] for r in plans}) == total
        trade(2005)
        trade(2001)
        trade(2010)
        moving = []
        for i in range(advances):
            t = time.perf_counter()
            trade(2011 + i)
            moving.append((time.perf_counter() - t) * 1000)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                'SELECT count(*),count(DISTINCT delta),count(DISTINCT extreme_fill) FROM spot_trail_bands'
            ).fetchone() == (len(deltas), len(deltas), 1)
            assert db.execute(
                'SELECT count(*),count(DISTINCT band) FROM spot_trail_legs WHERE band IS NOT NULL'
            ).fetchone() == (total, len(deltas))
        case.order(book, 'buy', amount * total, 1950)
        case.order(book, 'sell', '.003', 1960)
        t = time.perf_counter()
        cross = case.order(driver, 'buy', '.003', 1960)
        fanout = (time.perf_counter() - t) * 1000
        seq = f.api('/orders/receipt?order=' + cross['id'], driver)['items'][0]['seq']

        def read(item):
            pid, actor, k, _ = item
            r = peer.api('/spot/conditions?id=' + pid, actor)['items'][0]
            w = r['trailing'][k]
            assert (r['state'], w['crossing']['seq'], w['extreme']['price'], r['order']['filled']) == (
                'filled',
                seq,
                str(2010 + advances),
                '0.004',
            )
            if r[k].get('pegPriceType'):
                assert (
                    r['executionPricing']['fill'] == seq
                    and r['executionPricing']['quote']['peggedPrice'] == '1950'
                )
            return r['order']['id']

        with ThreadPoolExecutor(clients) as pool:
            executed = list(pool.map(read, plans))
        assert len(set(executed)) == total
        assert command(f, 'audit-spot-trailing') == dict(
            available=True, legs=total, bands=0, tracking=0, crossings=total, listActivations=0, mismatches=0
        )
        for check in (
            'audit-wallets',
            'audit-order-limits',
            'audit-spot-settlements',
            'audit-condition-pegs',
            'audit-spot-pegs',
            'audit-trade-fees',
        ):
            assert command(f, check)['mismatches'] == 0
        for s in sellers:
            assert (
                case.wallet(s, 'spot') == amount * 1950 * total / owners
                and case.wallet(s, 'spot', 'ETH', field='held') == 0
            )
        print(
            json.dumps(
                dict(
                    clients=clients,
                    services=2,
                    accounts=owners,
                    plans=total,
                    duplicates=total // 2,
                    highWaterUpdates=advances,
                    sharedBands=len(deltas),
                    independentFills=total,
                    fanoutMs=round(fanout, 2),
                    admissionsPerSecond=round(total / registration, 2),
                    admission=stats([x[3] for x in plans]),
                    pairedTapeOrders=stats(moving),
                    mismatches=0,
                )
            )
        )


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--clients', type=int, choices=(32, 64, 128), default=64)
    p.add_argument('--orders', type=int, choices=(96, 192, 384, 768), default=384)
    p.add_argument('--advances', type=int, choices=(32, 64, 96), default=64)
    a = p.parse_args()
    run(a.orders, a.clients, a.advances)
