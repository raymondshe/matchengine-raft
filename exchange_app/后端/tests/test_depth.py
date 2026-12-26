"""Price-level projections and shared market-depth snapshots through the normal server."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D, localcontext
from threading import Event
import select
import sqlite3
import time

from test_chart_stream import ChartSocket
from test_platform import PlatformCase

class Depth(PlatformCase):
    def book(self,source='venue-spot',symbol='ETHUSDT',want=200):
        return self.f.api(f'/depth?source={source}&symbol={symbol}',want=want)

    def test_orders_fills_cancels_and_freeze_agree_with_both_book_endpoints(self):
        seller,_,_=self.user('depthseller')
        buyer,uid,_=self.user('depthbuyer')
        self.credit(seller,4,native=True);self.move(seller,'spot',4,'ETH')
        self.credit(buyer,4500);self.move(buyer,'spot',4500)
        with closing(ChartSocket(self.f.base,depth=True)) as a, closing(ChartSocket(self.f.base,depth=True)) as b:
            empty=a.next('snapshot')
            self.assertEqual((empty['bids'],empty['asks']),([],[]))
            self.assertEqual(empty,b.next('snapshot'))
            x=self.order(seller,'sell','1.8',2050)
            y=self.order(seller,'sell','.6',2050)
            z=self.order(seller,'sell','.7',2060)
            self.assertEqual(self.order(buyer,'buy','1.1',2050)['filled'],'1.1')
            bid=self.order(buyer,'buy','.15',1999)
            current=self.book()
            grouped='/depth?source=venue-spot&symbol=ETHUSDT&step=100'
            totals=self.f.api(grouped)
            self.assertEqual(totals['asks'],[['2100','2']])
            self.assertEqual(totals['bands']['asks'],[{'first':'2050','last':'2060','count':2,'quote':'4107'}])
            self.assertEqual(totals['revision'],current['revision'])
            self.assertEqual(current['bids'],[['1999','0.15']])
            self.assertEqual(current['asks'],[['2050','1.3'],['2060','0.7']])
            self.assertGreater(int(current['revision']),int(empty['revision']))
            self.assertTrue(0<current['asOf']<=current['checkedAt'])
            for sock in (a,b):
                while (s:=sock.next('snapshot'))['revision']!=current['revision']: pass
                self.assertEqual((s['bids'],s['asks']),(current['bids'],current['asks']))
            legacy=self.f.api('/market?venue=spot&symbol=ETH')
            self.assertEqual([[v['price'],v['quantity']] for v in legacy['book']['sell']],current['asks'])
            self.assertEqual(legacy['fills'][0]['quantity'],'1.1')
            self.f.cmd(buyer,'cancel_order',id=bid['id'])
            self.order(buyer,'buy','.12',1999)
            self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=True,reason='冻结盘口回归')
            self.assertEqual(self.book()['bids'],[])
            self.assertEqual(self.f.api(grouped)['bids'],[])
            self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=False,reason='恢复账户')
            self.assertEqual(self.book()['bids'],[])
            self.assertEqual(self.book('venue-perp')['asks'],[])
            for r in (x,y,z): self.f.cmd(seller,'cancel_order',id=r['id'])
            self.assertEqual(self.book()['asks'],[])
            self.assertEqual(self.f.api(grouped)['asks'],[])

    def test_margin_shares_spot_levels_and_perpetual_fills_are_isolated(self):
        buyer,_,_=self.user('depthwallet')
        seller,_,_=self.user('depthperp')
        self.credit(buyer,3000);self.move(buyer,'spot',500);self.move(buyer,'margin:ETH',1000);self.move(buyer,'futures',1000)
        self.credit(seller,1000);self.move(seller,'futures',1000)
        spot=self.order(buyer,'buy','.05',1998)
        margin=self.order(buyer,'buy','.1',1998,wallet='margin')
        perp=self.order(buyer,'buy','.1',1998,venue='perp',leverage=2)
        ask=self.order(seller,'sell','.1',2002,venue='perp',leverage=2)
        with closing(ChartSocket(self.f.base,'venue-perp',depth=True)) as ws:
            initial=ws.next('snapshot')
            self.assertEqual(initial['bids'],[['1998','0.1']]);self.assertEqual(initial['asks'],[['2002','0.1']])
            self.assertEqual(self.book()['bids'],[['1998','0.15']])
            self.assertEqual(self.order(seller,'sell','.04',1998,venue='perp',leverage=2)['filled'],'0.04')
            self.assertEqual(ws.next('snapshot')['bids'],[['1998','0.06']])
            self.assertEqual(self.book()['bids'],[['1998','0.15']])
        for t,r in ((buyer,spot),(buyer,margin),(buyer,perp),(seller,ask)):self.f.cmd(t,'cancel_order',id=r['id'])
        self.assertEqual(self.book()['bids'],[])
        self.assertEqual(self.book('venue-perp')['bids'],[])

    def test_atomic_legacy_migration_wide_aggregation_and_truncation(self):
        token,uid,_=self.user('depthindex')
        # Generate legacy resting orders outside the live fixture's transaction loop.
        self.f.stop()
        schema="INSERT INTO orders(id,uid,venue,symbol,wallet,side,kind,price,quantity,remaining,reserve,lev,intent,state,created) VALUES(?,?,'spot','ETH','spot','sell','limit',?,?,?,0,1,'open','open',0)"
        try:
            with closing(sqlite3.connect(self.f.db)) as db,db:
                for name,kind in db.execute("SELECT name,type FROM sqlite_schema WHERE name LIKE 'depth_%' ORDER BY type DESC").fetchall():
                    if kind=='trigger': db.execute('DROP TRIGGER '+name)
                db.execute('DROP VIEW depth_change')
                db.execute('DROP TABLE depth_levels');db.execute('DROP TABLE depth_books')
                huge=1000000000*10**8
                orders=[(f'depth-huge-{i}',uid,2000*10**8,huge,huge) for i in range(120)]
                orders.extend((f'depth-level-{i}',uid,(2001+i)*10**8,10000,10000) for i in range(105))
                db.executemany(schema,orders)
        finally:self.f.start()
        try:
            s=self.book()
            self.assertEqual(s['asks'][0],['2000','120000000000'])
            self.assertTrue(s['askLimitReached']);self.assertEqual(len(s['asks']),100)
            self.assertEqual(self.f.api('/market')['book']['sell'][0]['quantity'],'120000000000')
            with closing(sqlite3.connect(self.f.db)) as db:
                db.execute("UPDATE orders SET price=1,remaining=1 WHERE id='depth-huge-0'")
                self.assertEqual(self.book()['revision'],s['revision'])
                db.rollback()
                db.execute("UPDATE orders SET price=200050000000, remaining=100000007 WHERE id='depth-huge-0'");db.commit()
            edited=self.book()
            self.assertEqual(edited['asks'][:2],[['2000','119000000000'],['2000.5','1.00000007']])
            self.f.stop();self.f.start()
            self.assertEqual(self.book()['revision'],edited['revision'])
            self.assertEqual(self.book()['asks'],edited['asks'])
        finally:
            with closing(sqlite3.connect(self.f.db)) as db,db:db.execute("DELETE FROM orders WHERE uid=?",(uid,))

    def test_public_snapshot_source_sequence_and_shared_fetch(self):
        path='/api/v3/depth';symbol='WIDEUSDT'
        body={'lastUpdateId':2**53+91,'bids':[['0.0000000000000012','120000000000.00000008']],'asks':[['0.0000000000000013','5']]}
        self.f.depth_books[path,symbol]=(200,body)
        with ThreadPoolExecutor(max_workers=16) as pool:
            pages=list(pool.map(lambda _:self.book('spot',symbol),range(40)))
        self.assertTrue(all(p==pages[0] for p in pages))
        self.assertEqual(pages[0]['revision'],str(body['lastUpdateId']))
        self.assertIsNone(pages[0]['asOf'])
        self.assertEqual(self.f.depth_requests.count((path,symbol,['100'])),1)
        with closing(ChartSocket(self.f.base,'spot',symbol=symbol,depth=True)) as stream:
            self.assertEqual(stream.next('snapshot'),pages[0])
        t=int(time.time()*1000)
        self.f.depth_books['/fapi/v1/depth',symbol]=(200,dict(body,T=t))
        self.assertEqual(self.book('perp',symbol)['asOf'],t)

    def test_complete_bands_cross_raw_limit_replay_and_journal_wrap(self):
        _,uid,_=self.user('bandarchive')
        group='/depth?source=venue-spot&symbol=ETHUSDT&step=100'
        scale=10**8
        unit=10**17
        def make(tag,side,p,qty):return (tag,uid,side,p,qty,qty)
        prices=[2000*scale+i*1000000 for i in range(1,152)]
        orders=[make(f'band-a-{i}','sell',p,unit+i) for i,p in enumerate(prices)]
        orders.extend(make(f'band-next-{i}','sell',(2200+100*i)*scale,scale) for i in range(101))
        orders.extend([make('band-zero','buy',1,1),make('band-zero-2','buy',59999999,2)])
        schema="INSERT INTO orders(id,uid,venue,symbol,wallet,side,kind,price,quantity,remaining,reserve,lev,intent,state,created) VALUES(?,?,'spot','ETH','spot',?,'limit',?,?,?,0,1,'open','open',0)"
        try:
            with closing(sqlite3.connect(self.f.db)) as db,db:db.executemany(schema,orders)
            raw=self.book()
            self.assertTrue(raw['askLimitReached'])
            def check(n):
                self.assertEqual(n['step'],'100')
                self.assertEqual(len(n['asks']),100)
                self.assertTrue(n['askLimitReached'])
                self.assertEqual(n['bids'],[['0','0.00000003']])
                self.assertEqual(n['bands']['bids'],[{'first':'0.59999999','last':'0.00000001','count':2,'quote':'0.0000000119999999'}])
                first=n['bands']['asks'][0]
                self.assertEqual((first['count'],first['first'],first['last']),(151,'2000.01','2001.51'))
                with closing(sqlite3.connect(self.f.db)) as db:
                    rows=db.execute("SELECT price,remaining FROM orders WHERE uid=? AND id LIKE 'band-a-%'",(uid,)).fetchall()
                self.assertEqual(D(n['asks'][0][1])*scale,sum(q for _,q in rows))
                with localcontext() as ctx:
                    ctx.prec=80
                    self.assertEqual(D(first['quote'])*scale**2,sum(p*q for p,q in rows))
            book=self.f.api(group);check(book)
            with closing(ChartSocket(self.f.base,path='/api'+group.replace('/depth?','/depth/stream?'))) as ws:
                initial=ws.next('snapshot');self.assertEqual(initial['bands'],book['bands'])
                with closing(sqlite3.connect(self.f.db)) as db,db:
                    db.execute("UPDATE orders SET remaining=remaining-1 WHERE id LIKE 'band-a-%'")
                latest=ws.next('snapshot');check(latest)
                self.assertGreater(int(latest['revision']),int(initial['revision']))
                self.assertEqual(latest['bands'],self.f.api(group)['bands'])
            with closing(sqlite3.connect(self.f.db)) as db,db:
                db.executemany("UPDATE orders SET remaining=remaining-1 WHERE id='band-a-0'",[()]*4100)
                self.assertEqual(db.execute("SELECT COUNT(*) FROM depth_level_changes WHERE venue='spot' AND symbol='ETH'").fetchone(),(4096,))
            final=self.f.api(group);check(final)
            self.f.stop();self.f.start()
            self.assertEqual(self.f.api(group)['bands'],final['bands'])
            for suffix in ('&step=0','&step=0.05x'):
                self.f.api('/depth?source=venue-spot&symbol=ETHUSDT'+suffix,want=400)
            self.f.api('/depth?source=spot&symbol=ETHUSDT&step=1',want=422)
        finally:
            with closing(sqlite3.connect(self.f.db)) as db,db:db.execute("DELETE FROM orders WHERE uid=?",(uid,))

    def test_public_failure_and_bad_market_never_substitute_another_book(self):
        for i,bids in enumerate(([['2','1'],['3','1']],[['3','1'],['3','2']],[['3','0']],[['3.','1']],[['3','1']]*101)):
            symbol=f'BAD{i}USDT'
            self.f.depth_books['/api/v3/depth',symbol]=(200,dict(lastUpdateId=1,bids=bids,asks=[]))
            self.book('spot',symbol,503)
        for code in (429,451):
            symbol=f'ERR{code}USDT'
            self.f.depth_books['/fapi/v1/depth',symbol]=(code,{})
            self.book('perp',symbol,code)
            self.book('perp',symbol,code)
            self.assertEqual(self.f.depth_requests.count(('/fapi/v1/depth',symbol,['100'])),1)
        self.book('venue-spot','BTCUSDT')
        self.book('venue-spot','XRPUSDT',422)
        self.book('venue-mark','ETHUSDT',422)
        self.book('spot','ethusdt',422)

    def test_heartbeat_waits_for_real_verification_and_preserves_band_identity(self):
        symbol='SLOWBOOKUSDT'
        armed,checking,release=Event(),Event(),Event()
        original=self.f.depth_books
        class DelayedProvider(dict):
            def get(self,key,default=None):
                if key==('/api/v3/depth',symbol) and armed.is_set():
                    checking.set()
                    release.wait(7)
                return super().get(key,default)
        self.f.depth_books=DelayedProvider(original)
        try:
            with closing(ChartSocket(self.f.base,'spot',symbol=symbol,depth=True)) as public, closing(ChartSocket(self.f.base,path='/api/depth/stream?source=venue-perp&symbol=BTCUSDT&step=5')) as local:
                initial=public.next('snapshot')
                group=local.next('snapshot')
                armed.set()
                self.assertTrue(checking.wait(10))
                # Past the transport heartbeat interval, the upstream read is still pending.
                self.assertFalse(select.select([public.conn],[],[],2.8)[0])
                release.set()
                self.assertEqual(public.next(),{'event':'heartbeat','revision':initial['revision'],'source':'spot','symbol':symbol})
                self.assertEqual(local.next(),{'event':'heartbeat','revision':group['revision'],'source':'venue-perp','symbol':'BTCUSDT','step':'5'})
        finally:
            release.set()
            self.f.depth_books=original
