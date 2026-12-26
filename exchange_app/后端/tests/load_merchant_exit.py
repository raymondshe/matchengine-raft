"""Run one funded merchant exit against unrelated live order flow on an isolated instance."""
import argparse
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier

from load_market import stats
from test_c2c_ads import AdHelpers


class Sandbox(AdHelpers):
    sandbox = True


def main(count, baseline=False, deferred=False):
    case = Sandbox()
    case.setUp()
    try:
        f = case.f
        maker, owner = case.merchant('withdraw-catalog')
        def publish(i):
            return f.cmd(maker, 'ad', side='buy' if i % 2 else 'sell', status='paused' if i % 7 == 0 else 'online',
                         price='7.13', minimum='.01', maximum='.02', quantity='.02', methods=['bank'])['id']
        with ThreadPoolExecutor(24) as pool:
            ads = list(pool.map(publish, range(count)))
        assert len(set(ads)) == count
        stock = Decimal('.02') * sum(i % 2 == 0 and i % 7 != 0 for i in range(count))
        customer = case.user('quote-observer')[0]
        quote = case.preview(customer, '.01')
        assert quote['merchant'] == owner and case.wallet(maker, field='held') == stock
        match_maker = case.user('exit-volume-maker')[0]
        f.cmd(match_maker, 'sandbox_fund')
        case.move(match_maker, 'futures', 600)
        takers = []
        for _ in range(16):
            t = case.user('exit-volume-taker')[0]
            f.cmd(t, 'sandbox_fund')
            case.move(t, 'futures', 100)
            takers.append(t)
        rounds = 6
        asks = case.order(match_maker, 'sell', str(Decimal('.05')*rounds*len(takers)), '100', sym='SOL', venue='perp', leverage=5)
        gate = Barrier(len(takers)+1)
        def submit(i):
            gate.wait(timeout=15)
            if i == len(takers):
                start = time.monotonic()
                ack = f.cmd(maker, 'merchant_exit', **({'defer': True} if deferred else {}))
                accepted = time.monotonic()
                if deferred and count >= 10000:
                    assert ack['status'] == 'closing'
                if deferred:
                    path = '/c2c/merchant/exits/' + ack['reference']
                    while ack['status'] != 'done':
                        assert time.monotonic() - start < 120, '退保未在限时内完成'
                        time.sleep(.05)
                        ack = f.api(path, maker)
                return start, time.monotonic(), accepted, ack
            time.sleep(.02)
            spans = []
            for _ in range(rounds):
                start = time.monotonic()
                ack = case.order(takers[i], 'buy', '.05', '100', sym='SOL', venue='perp', leverage=5)
                assert ack['filled'] == '0.05'
                spans.append((start,time.monotonic()))
            return spans
        with ThreadPoolExecutor(len(takers)+1) as pool:
            results = list(pool.map(submit, range(len(takers)+1)))
        begin,end,accepted,receipt = results[-1]
        trades = [s for batch in results[:-1] for s in batch]
        between = sum(begin <= b <= end for _,b in trades)
        assert receipt['returned'] == '100'
        case.place(customer, quote, want=409)
        assert case.preview(customer, '.01') is None
        assert (case.wallet(maker),case.wallet(maker,field='held'),case.wallet(maker,'merchant_bond',field='held')) == (1000,0,0)
        with closing(sqlite3.connect(f.db)) as db:
            batches = db.execute("SELECT COUNT(*),COUNT(DISTINCT batch) FROM c2c_ad_changes WHERE action='exit'").fetchone()
            assert batches[0] == count
            assert db.execute("SELECT COUNT(*) FROM fills WHERE sell=?", (asks['id'],)).fetchone()[0] == len(trades)
            assert not db.execute('PRAGMA foreign_key_check').fetchone()
        report = case.audit()['summary']
        assert report['mismatches'] == 0
        if not baseline:
            assert receipt['closedAds'] == count and Decimal(receipt['inventoryReleased']) == stock
            assert batches[1] == (count+127)//128
            if count >= 10000:
                assert between > 0
        case.tearDown()
        print(json.dumps(dict(ads=count, batches=batches[1], exit_ms=round((end-begin)*1000,2),
            deferred=deferred, first_response_ms=round((accepted-begin)*1000,2), fills=len(trades),
            completed_before_refund=between, concurrent_order=stats([(b-a)*1000 for a,b in trades]),
            bond_returned='100', inventory_released=str(stock), differences=report['mismatches'])))
    finally:
        case.doCleanups()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--ads', type=int, default=30000)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument('--baseline', action='store_true', help='compare earlier builds which return only the refund')
    modes.add_argument('--deferred', action='store_true', help='use the mobile workflow and poll its original receipt')
    args = parser.parse_args()
    if not 60 <= args.ads <= 60000:
        parser.error('广告数须在 60 至 60000 之间')
    main(args.ads, args.baseline, args.deferred)
