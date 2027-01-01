"""Authenticated candle markers and private execution pages against the actual matching engine."""
import re
import sqlite3
from pathlib import Path
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode

from fixture import Instance
from spot_delivery_fixture import before_deliveries
from test_platform import PlatformCase
from test_candle_bars import FRAMES, opened, fmt


class AccountCandles(PlatformCase):
    def marks(self, who, times, *, want=200, **opts):
        args = dict(source='venue-spot', symbol='ETHUSDT', interval='1m', account='spot', times=times)
        return self.f.api('/klines/mine', who, {**args, **opts}, want=want)

    def tape(self, who, time, *, want=200, **opts):
        args = dict(source='venue-spot', symbol='ETHUSDT', interval='1m', account='spot', openTime=time, side='buy')
        return self.f.api('/klines/mine/trades?' + urlencode({**args, **opts}), who, want=want)

    def pair(self, label):
        a, aid, _ = self.user(label + 'a')
        b, bid, _ = self.user(label + 'b')
        for user in (a,b):
            self.credit(user, 1200)
            self.move(user, 'spot', 500)
            self.credit(user, 1, native=True)
            self.move(user, 'spot', 1, 'ETH')
        return a, aid, b, bid

    def test_owned_directions_wallets_real_prices_all_intervals(self):
        a, aid, b, bid = self.pair('privatefills')
        other, _, _ = self.user('chartviewer')
        self.move(a,'margin:ETH',200)
        # A resting buy is partially executed twice, then the same owner sells and buys on isolated margin.
        buy = self.order(a,'buy','.12','1999.01')['id']
        sells = [self.order(b,'sell',q,'1998')['id'] for q in ('.02','.03')]
        self.f.cmd(a,'cancel_order',id=buy)
        self.order(b,'buy','.01','1997.12')
        sell = self.order(a,'sell','.01','1997.1')['id']
        self.order(b,'sell','.01','2002.14')
        margin = self.order(a,'buy','.01','2003',wallet='margin')['id']
        t = 1709164800 # Leap day, UTC
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute('UPDATE fills SET created=?,subsecond_ms=7 WHERE buy IN (?,?) OR sell=?',(t,buy,margin,sell))
        exp_buy = dict(trades='2',baseVolume='0.05',quoteVolume='99.9505')
        exp_sell = dict(trades='1',baseVolume='0.01',quoteVolume='19.9712')
        for frame in FRAMES:
            time = opened(t,frame) * 1000
            opts = dict(interval=frame)
            data = self.marks(a,[time],**opts)
            self.assertEqual(data['markers'],[dict(time=time,buy=exp_buy,sell=exp_sell)])
            self.assertEqual(data['revision'],next(v['revision'] for v in self.me(a)['chartVersions']
                                                   if v['wallet']=='spot' and v['symbol']=='ETH'))
            self.assertEqual(self.marks(a,[time],known=data['tag'],**opts).get('unchanged'),True)
            self.assertEqual(self.marks(other,[time],known=data['tag'],**opts)['markers'],[])
            self.assertEqual(self.marks(a,[time],account='margin',known=data['tag'],**opts)['markers'],
                             [dict(time=time,buy=dict(trades='1',baseVolume='0.01',quoteVolume='20.0214'))])
        start=t*1000
        page = self.tape(a,start,limit=1)
        second = self.tape(a,start,limit=1,cursor=page['nextCursor'])
        self.assertIsNone(second['nextCursor'])
        self.assertEqual(page['summary'],exp_buy)
        tape = page['rows'] + second['rows']
        for row in tape:
            self.assertEqual((row['orderId'],row['liquidity'],row['takerSide'],row['side'],row['time']),
                             (buy,'maker','sell','buy',start+7))
            self.assertTrue({aid,bid,*sells}.isdisjoint(row.values()))
        self.assertEqual(sum(Decimal(r['quoteVolume']) for r in tape),Decimal(exp_buy['quoteVolume']))
        self.assertEqual(sum(Decimal(r['quantity']) for r in tape),Decimal(exp_buy['baseVolume']))
        sale = self.tape(a,start,side='sell')['rows'][0]
        self.assertEqual((sale['orderId'],sale['liquidity'],sale['price']),(sell,'taker','1997.12'))
        self.assertEqual(self.tape(a,start,account='margin')['rows'][0]['orderId'],margin)
        self.assertEqual(self.tape(other,start)['rows'],[])
        for token,opts in [(other,{}),(a,{'side':'sell'}),(a,{'account':'margin'}),(a,{'interval':'1h'})]:
            self.tape(token,start,cursor=page['nextCursor'],want=422,**opts)
        # New fills in a candle update the marker and first-page summary; an already open tape keeps its watermark.
        self.order(b,'sell','.01','2001.55')
        later=self.order(a,'buy','.01','2002')['id']
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute('UPDATE fills SET created=?,subsecond_ms=19 WHERE buy=?',(t,later))
        self.assertEqual(self.tape(a,start,cursor=page['cursor'],limit=1)['rows'],page['rows'])
        self.assertEqual(self.tape(a,start)['summary'],dict(trades='3',baseVolume='0.06',quoteVolume='119.966'))
        self.assertEqual(self.tape(a,start)['rows'][0]['liquidity'],'taker')
        self.assertEqual(self.marks(a,[start])['markers'][0]['buy'],self.tape(a,start)['summary'])
        self.assertTrue(all('orderId' not in r for r in self.f.api('/klines/trades?' +
                         urlencode(dict(source='venue-spot',symbol='ETHUSDT',interval='1m',openTime=start)))['rows']))

    def test_scope_empty_books_open_cancel_freeze_and_revocation(self):
        who, uid, _ = self.user('markercontrol')
        self.credit(who,100); self.move(who,'spot',100)
        t=1709251200000
        empty=self.marks(who,[])
        self.assertEqual((empty['markers'],empty['revision']),([], '0'))
        buy = self.order(who,'buy','.01','1750')['id']
        result=self.marks(who,[],known=empty['tag'])
        self.assertNotEqual(empty['revision'],result['revision'])
        self.assertIn(buy,[o['id'] for o in self.me(who)['orders'] if o['state']=='open'])
        checked=self.marks(who,[t],known=result['tag'])
        self.assertEqual(checked['markers'],[])
        self.f.cmd(who,'cancel_order',id=buy)
        self.assertNotEqual(self.marks(who,[])['revision'],result['revision'])
        wide = [t+i*60000 for i in range(8193)]
        self.assertEqual(self.marks(who,wide)['markers'],[])
        for times,opts in [([t,t],{}),([t+1],{}),([t+60000,t],{}),(wide+[wide[-1]+60000],{}),
                           ([t],{'source':'spot'}),([t],{'source':'venue-mark'}),([t],{'account':'futures'}),
                           ([t],{'interval':'1w'}),([t+86400000],{'interval':'1M'})]:
            self.marks(who,times,want=422,**opts)
        self.marks('',[t],want=401); self.tape('',t,want=401)
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=True,reason='账户只读核查')
        self.assertEqual(self.marks(who,[t])['markers'],[])
        self.f.cmd(self.admin,'user_control',target=uid,field='banned',value=True,reason='会话撤销核查')
        self.marks(who,[t],want=401); self.tape(who,t,want=401)

    def test_perpetual_open_close_and_owner_side(self):
        a,_,_=self.user('contractmarkera');b,_,_=self.user('contractmarkerb')
        for who in (a,b):
            self.credit(who,1500); self.move(who,'futures',1500)
        f=dict(sym='BTC',venue='perp',leverage=5)
        self.order(a,'buy','.02',60000,**f)
        opening=self.order(b,'sell','.02',60000,**f)['id']
        lot=self.me(a)['contracts'][0]['id']
        close=self.order(a,'sell','.01',60200,intent='close',contract=lot,**f)['id']
        self.order(b,'buy','.01',60200,intent='close',contract=lot,**f)
        t=1737331200
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE fills SET created=? WHERE sell IN (?,?)',(t,opening,close))
        opts=dict(source='venue-perp',symbol='BTCUSDT',account='futures')
        data=self.marks(a,[t*1000],**opts)['markers'][0]
        self.assertEqual((data['buy']['quoteVolume'],data['sell']['quoteVolume']),('1200','602'))
        for who,side,intent,liquidity in [(a,'buy','open','maker'),(a,'sell','close','maker'),
                                          (b,'sell','open','taker'),(b,'buy','close','taker')]:
            row=self.tape(who,t*1000,side=side,**opts)['rows'][0]
            self.assertEqual((row['intent'],row['side'],row['liquidity']),(intent,side,liquidity))
        self.marks(a,[t*1000],account='spot',source='venue-perp',symbol='BTCUSDT',want=422)

    def test_historical_backfill_rollback_owner_repair_and_delete(self):
        # This case exercises repairs to archived, pre-delivery fills. Use a dedicated
        # database so deleting an archived chart row cannot invalidate another test's live receipt.
        self.f=Instance().__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        a,_,b,_=self.pair('backfillchart')
        new,uid,_=self.user('repairedowner')
        with closing(sqlite3.connect(self.f.db)) as db, db:
            before_deliveries(db)
        self.order(b,'sell','.02','2001')
        order=self.order(a,'buy','.02','2001')['id']
        t=1672531200
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE fills SET created=? WHERE buy=?',(t,order))
        read=lambda who:self.marks(who,[t*1000])['markers']
        expected=read(a)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM sqlite_schema WHERE name='spot_deliveries'").fetchone(),(0,))
        self.assertEqual(expected[0]['buy']['quoteVolume'],'40.02')
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            # Recreate just the derived chart schema at its original migration boundary.
            ddl=(Path(__file__).resolve().parents[1]/'account_candles.sql').read_text()
            names=re.findall(r'CREATE (?:TRIGGER|VIEW|TABLE) IF NOT EXISTS (\w+)',ddl,re.I)
            marks=','.join('?' for _ in names)
            old=db.execute(f"SELECT type,name FROM sqlite_schema WHERE name IN ({marks}) ORDER BY CASE type WHEN 'trigger' THEN 0 WHEN 'view' THEN 1 ELSE 2 END",names).fetchall()
            for kind,name in old:db.execute(f'DROP {kind} "{name}"')
        self.f.start()
        self.assertEqual(read(a),expected)
        stable=self.marks(a,[t*1000])
        self.f.stop();self.f.start()
        self.assertTrue(self.marks(a,[t*1000],known=stable['tag']).get('unchanged'))
        with closing(sqlite3.connect(self.f.db)) as db:
            buy,sell=db.execute('SELECT buy,sell FROM fills WHERE buy=?',(order,)).fetchone()
            big=2**63-1
            insert="INSERT INTO fills(buy,sell,venue,symbol,created,price,quantity,taker_side) VALUES(?,?,'spot','ETH',?,?,?,'buy')"
            db.executemany(insert,[(buy,sell,t+60,big,big),(buy,sell,t+60,big-1,big-2)])
            db.commit()
            wide=self.marks(a,[(t+60)*1000])['markers'][0]['buy']
            self.assertEqual(wide,dict(trades='2',baseVolume=fmt(2*big-2),
                                       quoteVolume=fmt(big*big//10**8+(big-1)*(big-2)//10**8)))
            db.execute('DELETE FROM fills WHERE buy=? AND created=? AND price=?',(order,t+60,big))
            db.commit()
            self.assertEqual(self.marks(a,[(t+60)*1000])['markers'][0]['buy']['quoteVolume'],
                             fmt((big-1)*(big-2)//10**8))
            db.execute('DELETE FROM fills WHERE buy=? AND created=?',(order,t+60));db.commit()
            db.execute('UPDATE fills SET quantity=1 WHERE buy=?',(order,))
            self.assertEqual(read(a),expected)
            db.rollback()
            self.assertEqual(read(a),expected)
            # A repaired historical leg becomes visible only to its actual owner. No counterpart id is exposed.
            db.execute('UPDATE orders SET uid=? WHERE id=?',(uid,order));db.commit()
            self.assertEqual(read(a),[]);self.assertEqual(read(new),expected)
            self.assertEqual(self.tape(a,t*1000)['rows'],[])
            db.execute('DELETE FROM fills WHERE buy=?',(order,));db.commit()
            self.assertEqual(read(new),[]);self.assertEqual(read(b),[])
