"""Contend for a finite ETH lending pool, match real orders, then reconcile every loan and wallet."""
import json
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal, ROUND_CEILING
from threading import Barrier
from load_market import stats
from test_platform import PlatformCase

WALLET = 'margin:ETH'


def main():
    case = PlatformCase()
    case.setUpClass()
    f = case.f
    clients, attempts = 32, 12
    try:
        case.credit(case.admin, '.64', native=True)
        f.cmd(case.admin, 'fund_pool', asset='ETH', quantity='.64')
        users = []
        for n in range(clients):
            token, uid, _ = case.user('loanload'+str(n))
            case.credit(token, 250)
            case.move(token, WALLET, 250)
            users.append((token, uid))
        depth, _, _ = case.user('loandepth')
        case.credit(depth, 2000)
        case.move(depth, 'spot', 2000)
        case.credit(depth, '.5', native=True)
        case.move(depth, 'spot', '.5', 'ETH')

        start = Barrier(clients)
        def compete(user):
            token, _ = user
            orders, latencies = [], []
            start.wait()
            for _ in range(attempts):
                t = time.perf_counter()
                r = case.order(token,'sell','.01',2010,wallet='margin',sideEffectType='MARGIN_BUY',
                               maxBorrow='.01',want=(200,422))
                latencies.append((time.perf_counter()-t)*1000)
                if 'id' in r:
                    assert r['state']=='open'
                    orders.append(r['id'])
                else:
                    assert '不足' in r['error'],r['error']
            return orders,latencies
        with ThreadPoolExecutor(clients) as ex:
            result = list(ex.map(compete,users))
        accepted = sum(len(ids) for ids,_ in result)
        assert accepted == 64
        assert case.me(depth)['marginAccount']['assets']['ETH']['pool'] == '0'
        assert case.order(depth,'buy','.32',2010)['filled']== '0.32'
        def cancel_open(user):
            token,_=user
            for row in case.me(token)['orders']:
                if row['state']=='open':
                    f.cmd(token,'cancel_order',id=row['id'])
        with ThreadPoolExecutor(clients) as ex:
            list(ex.map(cancel_open,users))
        assert Decimal(case.me(depth)['marginAccount']['assets']['ETH']['pool']) >= Decimal('.319999')
        case.order(depth,'sell','.45',1990)
        def cover(user):
            token,_=user
            wallet=case.me(token)['marginAccount']['assets']['ETH']
            owed=Decimal(wallet['owed'])
            if owed>0:
                qty=max(Decimal('.0026'),owed.quantize(Decimal('.0001'),rounding=ROUND_CEILING)+Decimal('.0001'))
                r=case.order(token,'buy',str(qty),1990,wallet='margin',sideEffectType='AUTO_REPAY')
                assert r['state']=='filled'
            assert case.me(token)['marginAccount']['assets']['ETH']['owed']=='0'
        with ThreadPoolExecutor(clients) as ex:
            list(ex.map(cover,users))
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('PRAGMA foreign_key_check').fetchall()==[]
            assert db.execute('SELECT COUNT(*) FROM loans WHERE principal<>0 OR interest<>0').fetchone()==(0,)
            assert db.execute('SELECT COUNT(*) FROM margin_loan_events WHERE open_principal<>0').fetchone()==(0,)
            assert db.execute("""SELECT COUNT(*) FROM margin_loan_events e WHERE (SELECT COUNT(*) FROM movements WHERE ref=e.reference)<>2
                    OR (SELECT SUM(free_delta+held_delta) FROM movements WHERE ref=e.reference)<>0""").fetchone()==(0,)
            assert db.execute("SELECT COUNT(*) FROM orders WHERE wallet=? AND (reserve<>0 OR borrow_reserve<>0 OR state='open')",(WALLET,)).fetchone()==(0,)
            receipts=db.execute('SELECT COUNT(*) FROM margin_loan_events').fetchone()[0]
            fills=db.execute("SELECT COUNT(*) FROM fills").fetchone()[0]
        case.tearDown()
        print(json.dumps({'clients':clients,'attempts':clients*attempts,'accepted':accepted,'insufficientPool':clients*attempts-accepted,
                          'actualFills':fills,'loanReceipts':receipts,'outstanding':0,'ledgerDifferences':0,
                          'orderLatency':stats([t for _,ls in result for t in ls])},ensure_ascii=False))
    finally:
        case.doClassCleanups()


if __name__=='__main__':
    main()
