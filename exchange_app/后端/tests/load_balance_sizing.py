"""Race percentage orders and their original retries across two writers sharing a ledger."""

from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal
from time import perf_counter
from uuid import uuid4

from fixture import Instance
from load_market import stats
from test_balance_sizing import BalanceSizing
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def submit(job):
    server, token, nonce, body = job
    start = perf_counter()
    reply = server.cmd(token, 'balance_order', nonce=nonce, want=(200, 422), **body)
    return (perf_counter() - start) * 1000, reply


def main():
    people = 8
    with Instance() as first, second_service(first) as second, ThreadPoolExecutor(16) as pool:
        case = BalanceSizing()
        case.f = first
        case.admin = first.api('/login', data=first.staff['平台管理员'])['token']
        case.setUp()
        buyers = [case.account('比例并发', 160) for _ in range(people)]
        maker = case.account('比例对手', eth=1)
        case.order(maker, 'sell', 1, 2000)
        terms = case.terms(price='2000', percent=50)
        order_ids, timings = set(), []
        for free in (160, 80, 40, 20, 10):
            quotes = list(pool.map(lambda token: case.size(token, terms), buyers))
            jobs = []
            for token, q in zip(buyers, quotes, strict=True):
                assert q['available'] == str(free) and q['used'] == str(free // 2)
                body = case.ticket(terms, q)
                for _ in range(2):
                    nonce = uuid4().hex
                    jobs.extend((server, token, nonce, body) for server in (first, second))
            results = list(pool.map(submit, jobs))
            timings.extend(ms for ms, _ in results)
            for i in range(0, len(results), 4):
                a, retry_a, b, retry_b = [out for _, out in results[i : i + 4]]
                assert a == retry_a and b == retry_b
                admitted = [r for r in (a, b) if 'id' in r]
                stale = [r for r in (a, b) if '超过已选比例' in r.get('error', '')]
                assert len(admitted) == len(stale) == 1
                order = admitted[0]
                assert order['state'] == 'filled' and order['balanceSizing']['used'] == str(free // 2)
                order_ids.add(order['id'])
        assert len(order_ids) == people * 5
        for buyer in buyers:
            assert case.wallet(buyer, 'spot') == 5
            assert case.wallet(buyer, 'spot', 'ETH') == Decimal('0.0775')
        assert case.wallet(maker, 'spot') == people * 155
        proof = command(first, 'audit-order-limits')
        assert (proof['balanceOrders'], proof['balanceDifferences'], proof['mismatches']) == (40, 0, 0)
        assert command(first, 'audit-spot-settlements')['mismatches'] == 0
        case.tearDown()
        print(
            f'{len(timings)} command attempts, {len(order_ids)} funded orders, '
            f'{people} reconciled buyers, zero differences, {stats(timings)}'
        )


if __name__ == '__main__':
    main()
