"""Mix funded spot fills, identical retries, market/wallet reads and financial audits on two Rust workers."""

from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
from threading import Barrier, Event
from time import perf_counter, sleep, time
import argparse
import json
import sqlite3
from unittest.mock import patch

from load_market import stats
from run_insurance_settlements import FundedExchange
from run_trade_commissions import publish
from test_c2c_ads import AdHelpers
from test_c2c_express_receiving import draft, fields, quote
from test_c2c_incoming import second_service
from test_c2c_payees import change, ref, save
from test_command_retries import key
from test_ledger_recovery import command


def main(rounds, buyers, trade_server=None, express=False, floating=False):
    traders, copies, readers, auditors = 32, 3, 56, 8
    rotation = buyers // traders
    count = traders * rounds
    capacity = ((rounds + rotation - 1) // rotation) * 6 + 12
    rails = ('bank', 'wechat', 'alipay')
    paths = ('/staff/ledger/audit', '/fees/audit', '/spot/settlements/audit', '/c2c/reconciliation')
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=3)
        f = e.f
        nodes = (f, stack.enter_context(second_service(f)))
        c = AdHelpers()
        c.f = f
        c.admin = e.admin
        maker, uid, _ = c.user('capacity-maker')
        stock = buyers * capacity + 32
        custody = e.deposit(maker, stock + 117)
        f.cmd(maker, 'merchant_apply')
        f.cmd(
            c.admin,
            'merchant_review',
            target=uid,
            decision='approved',
            required='100',
            reason='隔离链担保实收',
        )
        f.cmd(maker, 'merchant_pledge', quantity='100')
        if express:
            receiving = {rail: ref(save(f, maker, change(rail, fields=fields(rail, 1)))) for rail in rails}
            terms = {'price':'7'}
            if floating:
                f.c2c_reference_status=200
                f.c2c_reference=lambda: {'tether':{'cny':7,'last_updated_at':int(time())-1}}
                reference=f.api('/c2c/reference')
                assert reference['available']
                terms={'pricing':{'type':'floating','basisPoints':10000,'asOf':reference['reference']['asOf']}}
            ad = f.cmd(maker, 'ad', side='sell', **terms, quantity=str(stock), minimum='1',
                       maximum=str(capacity), methods=list(rails), payMethods=receiving)['id']
        else:
            ad = c.ad(maker, '7', stock=str(stock), high=str(capacity), rails=rails)
        users = []
        for i in range(buyers):
            # All fixtures arrive over one local interface. Honour the normal
            # signup and email windows while building the funded population.
            while True:
                quota = f.api('/staff/auth/request-limits', c.admin)
                if not any(
                    row['exhausted']
                    for row in quota['items']
                    if row['scope'] in ('signup_source', 'email_source')
                ):
                    break
                delay = max(0.05, quota['endMs'] / 1000 - time() + 0.05)
                print(f'Funded {i}/{buyers}; next registration window in {delay:.1f}s', flush=True)
                sleep(delay)
            customer, owner, _ = c.user('capacity-buyer-' + str(i))
            node = nodes[i % 2]
            channel = rails[i % len(rails)]
            if express:
                quoted = quote(node, customer, 'buy', channel, amount=str(capacity))
                assert quoted['ad'] == ad and quoted['receiving']['revision'] == 1
                number, order = key(), draft(quoted)
                if floating:
                    assert quoted['floatingPrice']['basisPoints']==10000
                    order['floatingPrice']=quoted['floatingPrice']
                peer = nodes[1 - i % 2]
                ack = peer.api('/command', customer, order, number)
                assert ack['expressReceiving'] == order['expressReceiving']
                if floating:
                    assert ack['floatingPrice']==quoted['floatingPrice']
                assert node.api('/command', customer, order, number) == ack
                oid = ack['id']
            else:
                oid = node.cmd(customer, 'p2p_order', ad=ad, quantity=str(capacity), channel=channel)['id']
            node.cmd(customer, 'p2p_step', id=oid, step='paid', payerReference='LOCAL-' + oid)
            node.release(maker, oid)
            c.move(customer, 'spot', str(capacity))
            users.append((customer, owner))
        if express:
            summary = f.api('/c2c/reconciliation', c.admin)['summary']
            assert summary['expressOrders'] == summary['expressReceivingAtQuote'] == buyers
            assert summary['expressReceivingDifferences'] == summary['mismatches'] == 0
            if floating:
                assert summary['floatingOrders']==buyers and summary['floatingDifferences']==0
        if trade_server:
            assert trade_server.is_file(), trade_server
            for node in nodes:
                node.stop()
            stack.enter_context(patch('fixture.BIN', trade_server.resolve()))
            for node in nodes:
                node.start()
        supply = Decimal('.003') * count
        tx = e.node.send_asset('ETH', custody, str(supply))
        e.node.finalize()
        assert f.verify(maker, 'ERC20', tx)['new'] == 1
        c.move(maker, 'spot', supply, 'ETH')
        publish(e, 'spot', 'ETH', 500, 1000)
        c.order(maker, 'sell', supply, 2000)
        order = dict(
            kind='order',
            venue='spot',
            wallet='spot',
            symbol='ETH',
            side='buy',
            type='limit',
            timeInForce='IOC',
            quantity='0.003',
            price='2000',
        )
        nonces = [[key() for _ in range(rounds)] for _ in range(traders)]
        trios = [Barrier(copies, timeout=20) for _ in range(traders)]
        workers = traders * copies + readers + auditors
        start = Barrier(workers + 1, timeout=35)
        finished = Event()

        def trade(index):
            group = index // copies
            samples = []
            start.wait()
            for j, n in enumerate(nonces[group]):
                token, _ = users[group + traders * (j % rotation)]
                trios[group].wait()
                now = perf_counter()
                ack = nodes[(group + j) % 2].api('/command', token, order, n)
                assert ack['filled'] == '0.003' and ack['state'] == 'filled', ack
                samples.append((ack['id'], (perf_counter() - now) * 1000))
            return samples

        def browse(i):
            samples = []
            start.wait()
            for j in range(rounds):
                token, owner = users[(i + readers * j) % buyers]
                now = perf_counter()
                node = nodes[(i + j) % 2]
                dest = (i + j) % 3
                if dest == 0:
                    assert node.api('/market?venue=spot&symbol=ETH')['rules']['quoteOrderQtyMarketAllowed']
                elif dest == 1:
                    page = node.api('/c2c/market?channel=wechat')
                    assert any(row['id'] == ad and row['bond_posted'] == '100' for row in page['items'])
                else:
                    assert node.api('/me', token)['user']['id'] == owner
                samples.append((perf_counter() - now) * 1000)
            return samples

        def audit(i):
            codes = Counter()
            start.wait()
            for j in range(rounds):
                if j and finished.is_set():
                    break
                page = nodes[(i // 4 + j) % 2].api(paths[(i + j) % len(paths)], c.admin, want=(200, 429, 503))
                if 'error' in page:
                    if page.get('code') == 'AUDIT_BUSY':
                        assert page['retryAfterMs'] == 1000
                        codes['checkpoint' if page.get('reason') == 'walCheckpoint' else 'capacity'] += 1
                        finished.wait(page['retryAfterMs'] / 1000)
                    else:
                        assert any(word in page['error'] for word in ('已有', '执行', '对账', '核对')), page
                        codes['sameReport'] += 1
                        finished.wait(1)
                else:
                    assert page.get('summary', page)['mismatches'] == 0, page
                    codes['completed'] += 1
            return codes

        with ThreadPoolExecutor(workers) as pool:
            writers = [pool.submit(trade, i) for i in range(traders * copies)]
            ordinary = [pool.submit(browse, i) for i in range(readers)]
            financial = [pool.submit(audit, i) for i in range(auditors)]
            begin = perf_counter()
            start.wait()
            try:
                receipts = [x.result() for x in writers]
                write_seconds = perf_counter() - begin
            finally:
                finished.set()
            reads = [ms for task in ordinary for ms in task.result()]
            audits = sum((task.result() for task in financial), Counter())
        all_ids = set()
        for i, (token, _) in enumerate(users):
            group = i % traders
            own_rounds = range(i // traders, rounds, rotation)
            current = receipts[group * copies : (group + 1) * copies]
            for j in own_rounds:
                ids = {row[j][0] for row in current}
                assert len(ids) == 1 and all_ids.isdisjoint(ids)
                all_ids.update(ids)
            # Check the original on the peer after completion as well.
            assert (
                nodes[1 - (group + own_rounds[-1]) % 2].api(
                    '/command', token, order, nonces[group][own_rounds[-1]]
                )['id']
                == current[0][own_rounds[-1]][0]
            )
            assert c.wallet(token, 'spot') == capacity - len(own_rounds) * 6
            assert c.wallet(token, 'spot', 'ETH') == Decimal('.002997') * len(own_rounds)
        assert len(all_ids) == count
        assert c.wallet(maker, 'spot') == Decimal('5.997') * count
        assert c.wallet(maker, 'spot', 'ETH', field='held') == 0
        assert c.wallet(maker, 'merchant_bond', field='held') == 100
        assert c.wallet(maker, field='held') == 32 and c.wallet(maker) == 17
        assert e.node.token_balance(custody) == (stock + 117) * 10**6
        assert command(f, 'audit-wallets')['mismatches'] == 0
        for path in paths:
            r = f.api(path, c.admin)
            assert r.get('summary', r)['mismatches'] == 0
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT count(*) FROM fills').fetchone() == (count,)
            assert db.execute('SELECT count(*) FROM trade_fill_fees').fetchone() == (2 * count,)
            assert not db.execute('pragma foreign_key_check').fetchall()
        queues = [node.api('/staff/trading-queue', c.admin) for node in nodes]
        assert all(q['inFlight'] == q['waitingReplays'] == q['audits']['inFlight'] == 0 for q in queues)
        assert all(q['audits']['peak'] <= q['audits']['capacity'] for q in queues)
        assert audits['completed'] and audits['capacity'] and sum(q['joined'] for q in queues) > 0
        c.tearDown()
        print(
            json.dumps(
                dict(
                    services=2,
                    clients=workers,
                    buyers=buyers,
                    c2cSettled=buyers,
                    floatingReceiptsChecked=buyers if floating else 0,
                    expressReceiptsChecked=buyers if express else 0,
                    channels=3,
                    bondUSDT=100,
                    spotFills=count,
                    simultaneousResends=count * (copies - 1),
                    crossProcessReceiptChecks=buyers,
                    joinedBeforeCommit=sum(q['joined'] for q in queues),
                    interactiveReads=len(reads),
                    financialAudits=dict(audits),
                    feeEntries=count * 2,
                    writeSeconds=round(write_seconds, 2),
                    fillsPerSecond=round(count / write_seconds, 2),
                    orderAckMs=stats([ms for orders in receipts for _, ms in orders]),
                    interactiveReadMs=stats(reads),
                    mismatches=0,
                    upgradedAfterFunding=bool(trade_server),
                    wal=[q.get('wal') for q in queues],
                )
            )
        )


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--rounds', type=int, default=48, choices=range(1, 1025), metavar='1..1024')
    parser.add_argument('--buyers', type=int, default=32, choices=(32, 64, 128, 256))
    parser.add_argument('--trade-server', type=Path, help='Switch both funded workers to this executable before trading')
    parser.add_argument('--express', action='store_true', help='Fund each trader through a quoted saved payment method')
    parser.add_argument('--floating', action='store_true', help='Use a protected floating-rate ad for the C2C funding flow')
    args = parser.parse_args()
    if args.rounds < args.buyers // 32:
        parser.error('Choose enough rounds for every funded account to trade.')
    main(args.rounds, args.buyers, args.trade_server, args.express or args.floating, args.floating)
