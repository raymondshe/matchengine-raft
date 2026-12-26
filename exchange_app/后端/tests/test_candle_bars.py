"""Station trade candles across upgrade, corrections and simultaneous readers."""
import sqlite3
import json
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from datetime import datetime, timezone
from decimal import Decimal
from threading import Barrier
from pathlib import Path
from urllib.parse import urlencode
from urllib.request import urlopen

from test_platform import PlatformCase


DAY = 86400
FRAMES = {'1s': 1, '1m': 60, '3m': 180, '5m': 300, '15m': 900, '30m': 1800,
          '1h': 3600, '2h': 7200, '4h': 14400, '6h': 21600, '8h': 28800, '12h': 43200,
          '1d': DAY, '3d': 3 * DAY, '1w': 7 * DAY, '1M': None}


def opened(ts, frame):
    d = datetime.fromtimestamp(ts, timezone.utc)
    if frame == '1M':
        return int(datetime(d.year, d.month, 1, tzinfo=timezone.utc).timestamp())
    if frame == '1w':
        return ts // DAY * DAY - d.weekday() * DAY
    return ts // FRAMES[frame] * FRAMES[frame]


def fmt(n):
    return f'{n // 10**8}.{n % 10**8:08d}'.rstrip('0').rstrip('.')


class TradeCandles(PlatformCase):
    def test_exchange_clock_is_public_fresh_and_uncached_for_parallel_chart_readers(self):
        def read(_):
            before = time.time_ns() // 1_000_000
            with urlopen(self.f.base + '/api/time', timeout=5) as response:
                self.assertIn('no-store', response.headers['Cache-Control'])
                stamp = json.load(response)['serverTime']
            self.assertIs(type(stamp), int)
            self.assertLessEqual(before, stamp)
            self.assertLessEqual(stamp, time.time_ns() // 1_000_000)

        with ThreadPoolExecutor(max_workers=12) as pool:
            list(pool.map(read, range(24)))

    def test_directional_turnover_multifill_and_fixed_point_extremes(self):
        a,_,_=self.user('activityseller')
        b,_,_=self.user('activitybuyer')
        self.credit(a,1,native=True)
        self.credit(b,1000)
        self.move(a,'spot',1,'ETH')
        self.move(b,'spot',1000)
        self.order(a,'sell','.02','1999.99')
        self.order(a,'sell','.03','2000.01')
        taking_buy=self.order(b,'buy','.05','2000.01')['id']
        self.order(b,'buy','.02','1990.99')
        taking_sell=self.order(a,'sell','.02','1990.99')['id']
        t=1746403200
        with closing(sqlite3.connect(self.f.db)) as db, db:
            self.assertEqual(db.execute("SELECT taker_side FROM fills WHERE buy=? OR sell=? ORDER BY seq",
                                        (taking_buy,taking_sell)).fetchall(),[('buy',),('buy',),('sell',)])
            db.execute('UPDATE fills SET created=? WHERE buy=? OR sell=?',(t,taking_buy,taking_sell))
            buyrefs=db.execute('SELECT buy,sell FROM fills WHERE buy=? ORDER BY seq LIMIT 1',(taking_buy,)).fetchone()
            sellrefs=db.execute('SELECT buy,sell FROM fills WHERE sell=?',(taking_sell,)).fetchone()
        buy_quote=199999000000*2000000//10**8+200001000000*3000000//10**8
        sell_quote=199099000000*2000000//10**8
        expected={'trades':'3','quoteVolume':fmt(buy_quote+sell_quote),'takerBuyVolume':'0.05','takerBuyQuoteVolume':fmt(buy_quote)}
        for frame in FRAMES:
            bucket=opened(t,frame)*1000
            result=self.history(frame,startTime=bucket,endTime=bucket,activity='true')
            self.assertEqual(result['rows'],[[bucket,'1999.99','2000.01','1990.99','1990.99','0.07']])
            self.assertEqual(result['activity'],{str(bucket):expected})
            self.assertEqual(self.history(frame,endTime=t*1000,limit=1,activity='true')['activity'],result['activity'])
        # Deliberately extreme imported values exercise the SQLite integer-only product
        # and carry through the two accumulator words, independently of the order-entry limits.
        max_i64=2**63-1
        extra=[(max_i64,max_i64),(99_999_999_999_999_997,99_999_999_999_999_999),(3,199999999),(1,99999999)]
        insert="INSERT INTO fills(buy,sell,venue,symbol,created,price,quantity) VALUES(?,?,'spot','ETH',?,?,?)"
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.executemany(insert,[(*sellrefs,t+1,p,q) for q,p in extra])
        opts=dict(startTime=(t+1)*1000,endTime=(t+1)*1000,activity='true')
        rich=self.history('1s',**opts)['activity'][str((t+1)*1000)]
        self.assertEqual(rich,{'trades':'4','quoteVolume':fmt(sum(q*p//10**8 for q,p in extra)),
                               'takerBuyVolume':'0','takerBuyQuoteVolume':'0'})
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute('UPDATE fills SET buy=?,sell=? WHERE created=? AND quantity=3',(*buyrefs,t+1))
        self.assertEqual(self.history('1s',**opts)['activity'][str((t+1)*1000)]['takerBuyQuoteVolume'],fmt(5))
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("UPDATE fills SET venue='perp' WHERE created=?",(t+1,))
        unknown=self.history('1s',**{**opts,'source':'venue-perp'})['activity'][str((t+1)*1000)]
        self.assertEqual(unknown,{'trades':'4','quoteVolume':rich['quoteVolume']})
        self.assertEqual(self.history('1s',**opts)['activity'],{})

    def references(self):
        seller, _, _ = self.user('candleseller')
        buyer, _, _ = self.user('candlebuyer')
        self.credit(seller, 1, native=True)
        self.credit(buyer, 1000)
        self.move(seller, 'spot', 1, 'ETH')
        self.move(buyer, 'spot', 1000)
        self.order(seller, 'sell', '.02', 2000)
        order = self.order(buyer, 'buy', '.02', 2000)
        with closing(sqlite3.connect(self.f.db)) as db:
            return db.execute('SELECT buy,sell FROM fills WHERE buy=?', (order['id'],)).fetchone()

    def history(self, frame, *, source='venue-spot', **bounds):
        args = dict(source=source, symbol='ETHUSDT', interval=frame, details='true', **bounds)
        return self.f.api('/klines?' + urlencode(args))

    def test_trade_tape_pins_pages_and_reconciles_to_the_candle(self):
        refs=self.references()
        start=1582934400
        insert="INSERT INTO fills(buy,sell,venue,symbol,created,price,quantity,taker_side) VALUES(?,?,'spot','ETH',?,?,?,?)"
        def add(rows):
            with closing(sqlite3.connect(self.f.db)) as db, db:
                db.executemany(insert,[(*refs,start+offset,price,quantity,side) for offset,price,quantity,side in rows])
        add([(1,100000001,300000000,'buy'), (7,199000001,123456789,'sell'), (1,100000002,200000002,'sell'),
             (-1,199999999,200000000,'sell'), (60,150000000,200000000,'buy'),(1,100000003,100000000,'buy')])
        def read(*,want=200,**kwargs):
            query={'source':'venue-spot','symbol':'ETHUSDT','interval':'1m','openTime':start*1000,'limit':2,**kwargs}
            return self.f.api('/klines/trades?'+urlencode(query),want=want)
        bars=self.history('1m',startTime=start*1000,endTime=start*1000,activity='true')
        page1=read()
        self.assertEqual([r['takerSide'] for r in page1['rows']],['sell','buy'])
        add([(2,121000000,7000000,'sell')])
        page2=read(cursor=page1['nextCursor'])
        self.assertIsNone(page2['nextCursor'])
        self.assertEqual(read(cursor=page1['cursor']),page1)
        rows=page1['rows']+page2['rows']
        self.assertEqual([r['time'] for r in rows],[(start+d)*1000 for d in (7,1,1,1)])
        self.assertEqual(len({r['seq'] for r in rows}),4)
        self.assertEqual(sorted((r['time'],int(r['seq'])) for r in rows),
                         [(r['time'],int(r['seq'])) for r in reversed(rows)])
        self.assertEqual(set(rows[0]),{'seq','time','price','quantity','quoteVolume','takerSide'})
        totals=bars['activity'][str(start*1000)]
        self.assertEqual(str(len(rows)),totals['trades'])
        self.assertEqual(sum(Decimal(r['quoteVolume']) for r in rows),Decimal(totals['quoteVolume']))
        self.assertEqual(sum(Decimal(r['quantity']) for r in rows if r['takerSide']=='buy'),Decimal(totals['takerBuyVolume']))
        self.assertEqual(len(read(limit=100)['rows']),5)
        self.f.stop()
        self.f.start()
        self.assertEqual(read(cursor=page1['cursor']),page1)
        self.assertEqual(len(read(interval='1d',limit=100)['rows']),6)
        for fields in ({'interval':'1M','openTime':start*1000},{'openTime':start*1000+1},{'source':'mark'},
                       {'source':'venue-mark'},{'limit':101},{'cursor':page1['cursor'],'interval':'1d'},
                       {'cursor':'invalid'},{'symbol':'XRPUSDT'}):
            read(want=422,**fields)
        feb=int(datetime(2020,2,1,tzinfo=timezone.utc).timestamp())
        month=read(interval='1M',openTime=feb*1000,limit=100)
        self.assertEqual(len(month['rows']),7)
        monday=opened(start,'1w')
        self.assertEqual(len(read(interval='1w',openTime=monday*1000,limit=100)['rows']),7)
        empty=read(source='venue-perp',symbol='SOLUSDT')
        self.assertEqual((empty['rows'],empty['nextCursor']),([],None))

    def test_perpetual_and_margin_show_their_executed_market(self):
        maker,_,_=self.user('flowmaker')
        taker,_,_=self.user('flowtaker')
        for user in (maker,taker):
            self.credit(user,1000)
            self.move(user,'futures',400)
        self.credit(maker,1,native=True)
        self.move(maker,'spot',1,'ETH')
        self.move(taker,'margin:ETH',200)
        self.order(maker,'buy','1','99.25',venue='perp',sym='SOL',leverage=5)
        perp=self.order(taker,'sell','1','99',venue='perp',sym='SOL',leverage=5)
        self.order(maker,'sell','.02','2001')
        spot=self.order(taker,'buy','.02','2001',wallet='margin')
        ts=1736553600
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE fills SET created=? WHERE sell=? OR buy=?',(ts,perp['id'],spot['id']))
        opts=dict(interval='1s',openTime=ts*1000)
        for source,symbol,value,side in [('venue-spot','ETHUSDT','40.02','buy'),('venue-perp','SOLUSDT','99.25','sell')]:
            tape=self.f.api('/klines/trades?'+urlencode(dict(source=source,symbol=symbol,**opts)))
            self.assertEqual([(r['quoteVolume'],r['takerSide']) for r in tape['rows']],[(value,side)])
            args=dict(source=source,symbol=symbol,interval='1s',startTime=ts*1000,endTime=ts*1000,details='true',activity='true')
            record=self.f.api('/klines?'+urlencode(args))['activity'][str(ts*1000)]
            self.assertEqual((record['trades'],record['quoteVolume'],record['takerBuyQuoteVolume']),
                             ('1',value,value if side=='buy' else '0'))

    def test_migration_replay_repair_and_all_intervals(self):
        refs = self.references()
        feb = 1709164800
        insert = "INSERT INTO fills(buy,sell,venue,symbol,created,price,quantity) VALUES(?,?,'spot','ETH',?,?,?)"
        with closing(sqlite3.connect(self.f.db)) as db, db:
            offsets = [800, -3600, 86400, 0, 15, 0, 9, -3*DAY, 3*DAY, 9000]
            db.executemany(insert, [(*refs, feb+d, (93+i)*10**8, 10**17) for i,d in enumerate(offsets)])
            db.executemany(insert, [(*refs, feb, 112*10**8, 10**17)] * 96)
            db.execute("INSERT INTO fills(buy,sell,venue,symbol,created,price,quantity) VALUES(?,?,'perp','ETH',?,1,2)", (*refs,feb))

        def verify():
            with closing(sqlite3.connect(self.f.db)) as db:
                ticks = list(db.execute("SELECT created,price,quantity FROM fills WHERE venue='spot' AND symbol='ETH' "
                                        "AND created<=? ORDER BY created,seq", (feb+4*DAY,)))
            for frame in FRAMES:
                groups = {}
                for stamp, price, volume in ticks:
                    t = opened(stamp, frame)
                    b = groups.setdefault(t, [price, price, price, price, 0, stamp])
                    b[1], b[2], b[3], b[4], b[5] = max(b[1],price), min(b[2],price), price, b[4]+volume, stamp
                bars = [[t*1000, *map(fmt, vals[:5])] for t,vals in groups.items()]
                oldest = next(iter(groups))
                newest = next(reversed(groups))
                with self.subTest(frame=frame):
                    head = self.history(frame, startTime=oldest*1000, endTime=newest*1000)
                    self.assertEqual(head['rows'], bars)
                    self.assertEqual(head['asOf'], groups[newest][5]*1000)
                    self.assertEqual(self.history(frame,endTime=newest*1000,limit=2)['rows'],bars[-2:])
                    self.assertEqual(self.history(frame,startTime=oldest*1000+1,endTime=newest*1000+1,limit=2)['rows'],bars[1:3])
        verify()
        with closing(sqlite3.connect(self.f.db)) as db:
            bindings=db.execute("SELECT uid,device_hash,generation,session_hash FROM account_devices ORDER BY uid").fetchall()
        # Upgrade a raw ledger and a database with the actual v1 chart schema.
        for layout in ('raw','v1'):
            self.f.stop()
            try:
                with closing(sqlite3.connect(self.f.db)) as db, db:
                    # Leverage changes use the position_account_change view, which
                    # did not exist in either legacy chart layout.
                    db.execute('DROP TRIGGER IF EXISTS leverage_effect')
                    # Rewind the derived chart and position indices. Account identity,
                    # protection cases and margin adjustment ledgers coexist with the old chart.
                    for kind, name in db.execute("SELECT type,name FROM sqlite_schema WHERE (name GLOB 'fill_bar*' OR "
                                                  "(type='trigger' AND (name GLOB 'account_*' OR name GLOB 'position_*')) OR "
                                                  "(type='view' AND name IN ('account_tick_input','account_part_remove','account_order_event_input','account_order_details','position_account_change')) OR "
                                                  "name IN ('account_ticks','account_candle_parts','account_chart_versions','account_order_events','position_risk_bounds')) AND type IN ('table','view','trigger') "
                                                  "ORDER BY CASE type WHEN 'trigger' THEN 1 WHEN 'view' THEN 2 ELSE 3 END").fetchall():
                        db.execute(f'DROP {kind} "{name}"')
                    db.execute('ALTER TABLE fills DROP COLUMN taker_side')
                    if layout == 'v1':
                        db.executescript((Path(__file__).parent/'fixtures/fill_bars_v1.sql').read_text())
                        db.execute("INSERT INTO fill_bar_input SELECT venue,symbol,span,created/span*span,created,seq,price,quantity FROM fills CROSS JOIN fill_bar_spans")
                        db.execute("INSERT INTO fill_bar_version VALUES(1)")
            finally:
                self.f.start()
            verify()
            with closing(sqlite3.connect(self.f.db)) as db:
                self.assertEqual(db.execute("SELECT COUNT(*) FROM sqlite_schema WHERE type='trigger' AND name='leverage_effect'").fetchone(),(1,))
                self.assertTrue(bindings==db.execute("SELECT uid,device_hash,generation,session_hash FROM account_devices ORDER BY uid").fetchall(),
                                "chart migration changed device authorizations")
                db.execute("SELECT restored_ms FROM account_outbound_changes LIMIT 1")
            details=self.history('1s',startTime=feb*1000,endTime=feb*1000,activity='true')['activity'][str(feb*1000)]
            with closing(sqlite3.connect(self.f.db)) as db:
                raw=db.execute("SELECT price,quantity FROM fills WHERE venue='spot' AND created=?",(feb,)).fetchall()
            self.assertEqual(details['quoteVolume'],fmt(sum(p*q//10**8 for p,q in raw)))
            self.assertEqual(details['trades'],str(len(raw)))
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("UPDATE fills SET price=12000000000,created=created-? WHERE venue='spot' AND created=?",(2*DAY,feb+15))
            db.execute("UPDATE fills SET venue='perp' WHERE venue='spot' AND created=?",(feb-3*DAY,))
            db.execute("DELETE FROM fills WHERE venue='spot' AND created=?",(feb+3*DAY,))
        verify()
        self.f.stop()
        self.f.start()
        verify()

    def test_atomic_visibility_and_rolled_back_executions(self):
        refs = self.references()
        t = 1640995200
        args = dict(startTime=t*1000,endTime=t*1000)
        insert = "INSERT INTO fills(buy,sell,venue,symbol,created,price,quantity) VALUES(?,?,'spot','ETH',?,?,100000000)"
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute(insert,(*refs,t,1))
            self.assertEqual(self.history('1s',**args)['rows'],[])
            db.rollback()
            self.assertEqual(self.history('1s',**args)['rows'],[])
        ready = Barrier(5)
        def writer():
            with closing(sqlite3.connect(self.f.db)) as db:
                ready.wait()
                for i in range(1,25):
                    with db:
                        db.executemany(insert,[(*refs,t,2*i-1),(*refs,t,2*i)])
        def read():
            ready.wait()
            for _ in range(20):
                rows = self.history('1m',**args)['rows']
                if rows:
                    _, op, high, low, close, volume = rows[0]
                    self.assertEqual(int(volume)%2,0)
                    self.assertEqual((op,high,low,close), (fmt(1),fmt(int(volume)),fmt(1),fmt(int(volume))))
        with ThreadPoolExecutor(5) as pool:
            futures = [pool.submit(writer)] + [pool.submit(read) for _ in range(4)]
            for item in futures:
                item.result()
        self.assertEqual(self.history('1d',**args)['rows'][0][-1], '48')
