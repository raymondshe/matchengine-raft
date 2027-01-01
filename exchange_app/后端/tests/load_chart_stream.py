"""Measure real order submission to chart delivery with isolated funded accounts."""
import argparse
import math
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from threading import Barrier
from test_chart_stream import ChartSocket
from test_platform import PlatformCase


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--viewers', type=int, default=128)
    parser.add_argument('--writers', type=int, default=24)
    parser.add_argument('--orders', type=int, default=20, help='orders per writer')
    args = parser.parse_args()
    if not (1 <= args.viewers <= 256 and 1 <= args.writers <= 32 and 1 <= args.orders <= 100):
        parser.error('expected 1–256 viewers, 1–32 writers, 1–100 orders per writer')
    total = 1 + args.writers * args.orders
    case = PlatformCase()
    case.setUpClass()
    try:
        seller,_,_ = case.user('streamloadmaker')
        buyer,_,_ = case.user('streamloadbuyer')
        quantity = Decimal(total)/100
        case.credit(seller,quantity,native=True)
        case.credit(buyer,total*20)
        case.move(seller,'spot',quantity,'ETH')
        case.move(buyer,'spot',total*20)
        case.order(seller,'sell',quantity,2000)
        with ExitStack() as stack, ThreadPoolExecutor(max_workers=args.viewers) as readers:
            sockets=list(readers.map(lambda _: ChartSocket(case.f.base),range(args.viewers)))
            for ws in sockets:
                stack.enter_context(closing(ws))
                ws.conn.settimeout(25)
            assert all(s.next('snapshot')['rows']==[] for s in sockets)
            def until_count(ws,count):
                deadline=time.monotonic()+25
                while time.monotonic()<deadline:
                    msg=ws.next()
                    if msg['event']=='heartbeat' or not msg.get('rows'): continue
                    stamp=msg['rows'][-1][0]
                    if int(msg['activity'][str(stamp)]['trades'])==count:
                        return time.perf_counter(),msg
                raise TimeoutError(f'subscriber did not receive {count} confirmed fills')
            ready_readers=Barrier(args.viewers+1)
            def first_update(ws):
                ready_readers.wait(timeout=12)
                return until_count(ws,1)
            first_reads=[readers.submit(first_update,s) for s in sockets]
            ready_readers.wait(timeout=12)
            start=time.perf_counter()
            case.order(buyer,'buy','.01',2000)
            first=[task.result() for task in first_reads]
            delays=sorted((t-start)*1000 for t,_ in first)
            ready=Barrier(args.writers + args.viewers)
            def timed_reader(ws):
                ready.wait(timeout=12)
                start = time.perf_counter()
                before = time.time_ns() // 1_000_000
                stamp = case.f.api('/time')['serverTime']
                assert before <= stamp <= time.time_ns() // 1_000_000
                elapsed_ms = (time.perf_counter() - start) * 1000
                return elapsed_ms, until_count(ws, total)

            def orders(_):
                ready.wait(timeout=12)
                for _ in range(args.orders):
                    assert case.order(buyer,'buy','.01',2000)['state']=='filled'
            final=[readers.submit(timed_reader,s) for s in sockets]
            start=time.perf_counter()
            with ThreadPoolExecutor(max_workers=args.writers) as writers:
                list(writers.map(orders,range(args.writers)))
            acknowledged=time.perf_counter()
            clocks, arrivals = zip(*(task.result() for task in final))
            canonical=case.f.api('/klines?source=venue-spot&symbol=ETHUSDT&interval=1d&details=true&activity=true')
            assert all(m['rows']==canonical['rows'] and m['activity']==canonical['activity'] for _,m in arrivals)
            activity=next(iter(canonical['activity'].values()))
            assert activity['trades']==str(total) and Decimal(activity['quoteVolume'])==total*20
            print(f'{args.viewers} 个连续订阅，单笔从下单发起到收到更新 P95 {delays[math.ceil(.95*len(delays))-1]:.2f} ms')
            print(f'{len(clocks)} 个看图客户端在撮合期间同时校时，响应 P95 {sorted(clocks)[math.ceil(.95*len(clocks))-1]:.2f} ms')
            print(f'{args.writers} 个下单客户端，{total-1} 笔撮合，用时 {acknowledged-start:.3f} s，'
                  f'{(total-1)/(acknowledged-start):.1f} 笔/s，最后一笔应答后全部订阅收齐 {max(0,max(t for t,_ in arrivals)-acknowledged)*1000:.2f} ms')
            print(f'每个订阅与账本均为 {total} 笔 / {quantity} ETH / {total*20} USDT')
        case.tearDown()
    finally:
        case.doClassCleanups()


if __name__=='__main__':
    main()
