"""Exercise funded spot and derivatives matching with fees, retries and concurrent readers."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from threading import Barrier, Event
import argparse
import json
import sqlite3
import time
import uuid

from load_market import stats
from run_insurance_settlements import FundedExchange
from run_trade_commissions import publish


def main(writers, readers, rounds, subscribers=0, settlements=False, quote_market=False, notices=False):
    fills_per_book = writers * rounds // 2
    supply = Decimal('.01')*fills_per_book
    perp_cash = 2*fills_per_book
    spot_budget = 20*(rounds//2)+10
    perp_budget = 2*(rounds//2)+6
    with ExitStack() as stack:
        exchange = FundedExchange(stack, capacity=writers+5)
        case, server = exchange.case, exchange.f
        spot = publish(exchange, 'spot', 'ETH', 500, 1000)
        perp = publish(exchange, 'perp', 'SOL', 200, 500)
        maker, maker_id, _ = case.user('fee-depth')
        address = exchange.deposit(maker, perp_cash)
        tx = exchange.node.send_asset('ETH', address, str(supply))
        exchange.node.finalize()
        assert server.verify(maker, 'ERC20', tx)['new'] == 1
        case.move(maker, 'spot', supply, 'ETH')
        case.move(maker, 'futures', perp_cash)
        case.order(maker, 'sell', str(supply), 2000)
        exchange.order(maker, 'sell', str(Decimal('.1')*fills_per_book), 100)
        accounts = []
        signup_window, registrations = int(time.time())//300, 1
        for n in range(writers):
            # Prepare independent customers through the ordinary per-IP admission limit.
            while registrations >= 40 and int(time.time())//300 == signup_window:
                time.sleep(min(10, max(.25, (signup_window+1)*300-time.time()+.25)))
            if int(time.time())//300 != signup_window:
                signup_window, registrations = int(time.time())//300, 0
            token, _, _ = case.user('fee-volume-'+str(n))
            registrations += 1
            exchange.deposit(token, spot_budget+perp_budget)
            case.move(token, 'spot', spot_budget)
            case.move(token, 'futures', perp_budget)
            accounts.append(token)
        gate = Barrier(writers+readers+1)
        first_spot_fill = Event()

        def writer(i):
            samples = []
            gate.wait()
            for j in range(rounds):
                is_spot = (i+j)%2 == 0
                ticket = dict(venue='spot' if is_spot else 'perp', symbol='ETH' if is_spot else 'SOL',
                              type='limit', side='buy', quantity='0.01' if is_spot else '0.1',
                              price='2000' if is_spot else '100', timeInForce='IOC', feeRevision=spot if is_spot else perp)
                expected_base=ticket['quantity']
                if is_spot and quote_market:
                    del ticket['quantity'],ticket['timeInForce']
                    ticket.update(type='market',quoteOrderQty='20')
                if not is_spot:
                    ticket['leverage'] = 10
                nonce = uuid.uuid4().hex
                start = time.perf_counter()
                result = server.cmd(accounts[i], 'order', nonce=nonce, **ticket)
                samples.append((time.perf_counter()-start)*1000)
                assert result['state'] == 'filled' and result['filled'] == expected_base
                if is_spot and settlements:
                    first_spot_fill.set()
                if is_spot and quote_market:
                    q=result['quoteOrder']
                    assert (q['gross'],q['unfilled'],q['net'],q['outcome'])==('20','0','0.00999','target')
                if j%8 == 0:
                    assert server.cmd(accounts[i], 'order', nonce=nonce, **ticket) == result
            return samples

        def reader(i):
            samples = []
            settlement_reads = 0
            gate.wait()
            if settlements and i%4 == 0:
                assert first_spot_fill.wait(30), 'No completed spot trade for the settlement reader'
            for j in range(rounds):
                start = time.perf_counter()
                if i%2:
                    q, rate = ('spot&symbol=ETH',spot) if j%2 else ('perp&symbol=SOL',perp)
                    assert server.api('/market?venue='+q)['rules']['feeSchedule']['revision'] == rate
                else:
                    ledger = server.api('/fees/entries?venue=spot&symbol=ETH', exchange.admin)
                    assert len(ledger['items']) <= 40 and len(ledger['items'])%2 == 0
                    if settlements and i%4==0 and ledger['items'] and j%4==0:
                        sale=next(r for r in ledger['items'] if r['side']=='sell')
                        receipt=server.api('/spot/settlements/receipt?order='+sale['order']+'&fill='+sale['fill'],maker)
                        assert receipt['owner']==maker_id and receipt['evidence']=='posted'
                        assert (receipt['incoming']['gross'],receipt['incoming']['fee'],receipt['incoming']['available'])==('20','0.01','19.99')
                        fee=next(m for m in receipt['movements'] if m['kind']=='成交手续费')
                        assert server.api('/spot/settlements/receipt?movement='+fee['seq'],maker)==receipt
                        settlement_reads+=2
                samples.append((time.perf_counter()-start)*1000)
            return samples,settlement_reads

        stream_metrics = {}
        if subscribers:
            from account_stream_load import Subscriptions
            subscriptions = Subscriptions(stack, server, accounts[:subscribers], rounds, notices)
        with ThreadPoolExecutor(writers+readers+subscribers) as pool:
            monitors = [pool.submit(subscriptions.read, i) for i in range(subscribers)]
            orders = [pool.submit(writer,i) for i in range(writers)]
            queries = [pool.submit(reader,i) for i in range(readers)]
            gate.wait()
            start = time.perf_counter()
            trade_latencies = [t for job in orders for t in job.result()]
            elapsed = time.perf_counter()-start
            results=[job.result() for job in queries]
            read_latencies=[t for samples,_ in results for t in samples]
            settlement_reads=sum(count for _,count in results)
            if subscribers:
                stream_metrics = subscriptions.report(monitors)
        audit = server.api('/fees/audit', exchange.admin)
        assert (audit['entries'],audit['mismatches']) == (2*writers*rounds,0), audit
        balances = {r['asset']:Decimal(r['amount']) for r in server.api('/fees/admin?venue=spot&symbol=ETH',exchange.admin)['balances']}
        assert balances == {'ETH':Decimal('.00001')*fills_per_book,'USDT':Decimal('.017')*fills_per_book}, balances
        with closing(sqlite3.connect(server.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM orders WHERE state='open' OR reserve<>0").fetchone() == (0,)
            assert dict(db.execute('SELECT venue,COUNT(*) FROM fills GROUP BY venue')) == {'spot':fills_per_book,'perp':fills_per_book}
            assert db.execute('PRAGMA foreign_key_check').fetchall() == []
        deliveries=server.api('/spot/settlements/audit',exchange.admin)
        assert (deliveries['receipts'],deliveries['mismatches'])==(fills_per_book,0),deliveries
        quotes=server.api('/orders/quote-market/audit',exchange.admin) if quote_market else None
        if quotes:
            assert (quotes['orders'],quotes['mismatches'])==(fills_per_book,0),quotes
        if settlements and readers and rounds>=4:
            assert settlement_reads>0
        case.tearDown()
        print(json.dumps({**stream_metrics,'concurrentClients':writers+readers, 'spotFills':fills_per_book, 'perpFills':fills_per_book,
                          'duplicateSubmissions':writers*(rounds//8), 'reads':len(read_latencies), 'feeEntries':audit['entries'],'quoteOrders':quotes['orders'] if quotes else 0,'deliveryReceipts':deliveries['receipts'],'deliveryReads':settlement_reads,
                          'localFillsPerSecond':round(writers*rounds/elapsed,1), 'order':stats(trade_latencies),
                          'read':stats(read_latencies),'mismatches':audit['mismatches']}))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--traders', type=int, default=16)
    parser.add_argument('--readers', type=int, default=8)
    parser.add_argument('--rounds', type=int, default=64)
    parser.add_argument('--subscriptions', type=int, default=0)
    parser.add_argument('--settlements', action='store_true', help='Read and reverse-check wallet settlements during matching')
    parser.add_argument('--quote-market',action='store_true',help='Submit all spot orders by USDT amount and verify the signed accounting evidence')
    parser.add_argument('--notices', action='store_true', help='Verify per-side notifications and account read positions')
    args = parser.parse_args()
    if args.notices and not args.subscriptions:
        parser.error('Use at least one subscription with --notices')
    if not 0 <= args.subscriptions <= args.traders:
        parser.error('Subscriptions must be between zero and the number of traders.')
    if args.traders<1 or args.readers<1 or args.rounds<8 or args.rounds%8:
        parser.error('Use positive client counts and rounds divisible by 8.')
    main(args.traders,args.readers,args.rounds,args.subscriptions,args.settlements,args.quote_market,args.notices)
