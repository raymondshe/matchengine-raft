"""Mobile portfolio valuation, whole-account position pages and pinned reduce-only capacity."""
from fixture import perp_sample
import sqlite3
import time
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode

from test_platform import PlatformCase

S=10**8

class PositionPages(PlatformCase):
    sandbox=True

    def account(self,label):
        t,uid,_=self.user(label)
        self.f.cmd(t,'sandbox_fund');self.move(t,'futures',900)
        return t,uid

    def pair(self,long,short,q,p,sym='BTC'):
        self.order(long,'buy',q,p,venue='perp',sym=sym,leverage=10)
        self.assertEqual(self.order(short,'sell',q,p,venue='perp',sym=sym,leverage=10)['state'],'filled')

    def page(self,t='',want=200,**params):
        return self.f.api('/positions/history?'+urlencode(params),t,want=want)

    def summary(self,t):
        return self.f.api('/me?positions=paged',t)

    def test_close_quote_matches_actual_partial_settlement_and_caps_collateral(self):
        long,lid=self.account('quote-long');short,sid=self.account('quote-short')
        other,_=self.account('quote-visitor')
        self.pair(long,short,'.01','60000')
        cid=self.page(long)['items'][0]['id']
        def quote(who,q,price,want=200):
            return self.f.api('/positions/close-quote',who,{'contract':cid,'quantity':q,'price':price},want=want)
        quote(other,'.004','60200',422);quote('','.004','60200',401)
        quote(long,'.00001','60200',422);quote(long,'.001','60200.001',422)
        before=self.wallet(long,'futures')
        sell=quote(long,'.004','60200');buy=quote(short,'.004','60200')
        band=sell['priceBand']
        self.assertEqual((band['allowed'],band['mark'],band['low'],band['high']),(True,'60000','54000','66000'))
        self.assertGreater(band['atMs'],0)
        self.assertTrue(quote(short,'.004','66000')['priceBand']['allowed'])
        self.assertFalse(quote(short,'.004','66000.01')['priceBand']['allowed'])
        self.assertEqual((sell['owner'],sell['side'],sell['margin'],sell['pnl'],sell['return']),(lid,'sell','24','0.8','24.8'))
        self.assertEqual((buy['owner'],buy['side'],buy['margin'],buy['pnl'],buy['return']),(sid,'buy','24','-0.8','23.2'))
        cap=quote(short,'.004','95000')
        self.assertFalse(cap['priceBand']['allowed'])
        self.assertEqual((cap['pnl'],cap['return']),('-24','0'))
        self.assertEqual(self.wallet(long,'futures'),before)
        self.order(long,'sell','.004','60200',venue='perp',sym='BTC',intent='close',contract=cid)
        quote(long,'.01','60200',422)
        self.assertEqual(quote(long,'.006','60200')['closeable'],'0.006')
        self.order(short,'buy','.004','60200',venue='perp',sym='BTC',intent='close',contract=cid)
        self.assertEqual(self.wallet(long,'futures')-before,Decimal(sell['return']))
        self.assertEqual(self.page(long,selected=cid)['selected']['quantity'],'0.006')

    def test_pages_can_pin_an_older_lot_and_cursor_survives_its_settlement(self):
        a,aid=self.account('paged-long');b,_=self.account('paged-short')
        other,_=self.account('paged-other')
        for _ in range(26):self.pair(a,b,'.001','60000')
        legacy=self.me(a)['contracts']
        small=self.summary(a)
        self.assertEqual((small['contracts'],small['positionSummary']),([],{'open':26,'unrealized':'0'}))
        self.assertEqual(len(legacy),26)
        ids=[r['id'] for r in legacy]
        book=self.page(a,limit=5,selected=ids[20])
        self.assertEqual(([r['id'] for r in book['items']],book['selected']['id'],book['next']),(ids[:5],ids[20],ids[4]))
        self.assertTrue(all(r['buyer']==aid for r in book['items']))
        pos=ids[20]
        ask=self.order(a,'sell','.0004','60500',sym='BTC',venue='perp',intent='close',contract=pos)['id']
        sel=self.page(a,limit=2,selected=pos)['selected']
        self.assertEqual((sel['pendingClose'],sel['closeable']),('0.0004','0.0006'))
        self.f.cmd(a,'cancel_order',id=ask)
        cursor=book['next']
        for who,side in [(a,'sell'),(b,'buy')]:
            self.order(who,side,'.001','60000',sym='BTC',venue='perp',intent='close',contract=cursor)
        self.pair(a,b,'.001','60000')
        later=self.page(a,limit=5,before=cursor,selected=cursor)
        self.assertIsNone(later['selected'])
        self.assertEqual([r['id'] for r in later['items']],ids[5:10])
        closed=self.page(a,state='closed')
        self.assertEqual([(r['id'],r['closeable']) for r in closed['items']],[(cursor,'0')])
        self.assertEqual(self.summary(a)['positionSummary']['open'],26)
        self.assertIsNone(self.page(other,selected=pos)['selected'])
        self.page(other,before=pos,want=422);self.page('',want=401)
        self.page(a,state='unknown',want=422);self.page(a,limit=101,want=422)
        self.f.api('/me?positions=invalid',a,want=422)

    def test_account_valuation_is_exact_across_both_sides_assets_and_mark_freshness(self):
        a,aid=self.account('valued-both');b,_=self.account('valued-btc-short');c,_=self.account('valued-eth-long')
        empty,_=self.account('valued-empty')
        self.pair(a,b,'.02','60000');self.pair(c,a,'.1','2000','ETH')
        try:
            self.f.prices.update(BTC=61234.56,ETH=2022.22)
            self.f.stop();self.f.start()
            expected=Decimal('0.02')*Decimal('1234.56')-Decimal('0.1')*Decimal('22.22')
            self.wait_for(lambda:Decimal(self.summary(a)['positionSummary']['unrealized'])==expected)
            full=self.me(a)
            self.assertEqual(sum(Decimal(x['unrealized']) for x in full['contracts']),expected)
            for _ in range(3):
                summary=self.summary(a)['positionSummary']
                self.assertEqual((summary['open'],Decimal(summary['unrealized'])),(2,expected))
                self.assertEqual(self.summary(empty)['positionSummary'],{'open':0,'unrealized':'0'})
            self.assertEqual(Decimal(self.summary(b)['positionSummary']['unrealized']),Decimal('-24.6912'))
            self.assertEqual(Decimal(self.summary(c)['positionSummary']['unrealized']),Decimal('2.222'))
            self.f.mark_times['ETH']=int(time.time()*1000)-110000
            with closing(sqlite3.connect(self.f.db)) as db,db:
                db.execute("DELETE FROM mark_samples WHERE symbol='ETH'")
                perp_sample(db,'ETH',self.f.mark_times['ETH'],202222*S//100)
            self.assertIsNone(self.summary(a)['positionSummary']['unrealized'])
            self.assertIsNone(self.summary(c)['positionSummary']['unrealized'])
            self.assertEqual(self.summary(empty)['positionSummary']['unrealized'],'0')
            self.assertEqual(Decimal(self.summary(b)['positionSummary']['unrealized']),Decimal('-24.6912'))
        finally:
            self.f.mark_times.pop('ETH',None);self.f.prices.update(ETH=2000,BTC=60000)
            self.f.stop();self.f.start()

    def test_more_than_recent_closed_records_remain_reachable_after_restart(self):
        a,_=self.account('archived-position-owner');b,_=self.account('archived-position-peer')
        self.pair(a,b,'.001','60000')
        cid=self.page(a)['items'][0]['id']
        for who,side in [(a,'sell'),(b,'buy')]:
            self.order(who,side,'.001','60000',sym='BTC',venue='perp',intent='close',contract=cid)
        # Older settled rows on the same ledger have no active collateral.
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.executemany("""INSERT INTO contracts(id,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,exit,pnl,created,closed)
                    SELECT ?,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,exit,pnl,created,closed FROM contracts WHERE id=?""",
                    [('closed-history-'+str(i),cid) for i in range(180)])
        self.f.stop();self.f.start()
        seen=set();cursor=None
        while True:
            p=self.page(a,state='closed',limit=17,**({'before':cursor} if cursor else {}))
            for r in p['items']:
                self.assertNotIn(r['id'],seen);seen.add(r['id']);self.assertEqual(r['state'],'settled')
            cursor=p['next']
            if not cursor:break
        self.assertEqual(len(seen),181);self.assertIn(cid,seen)
        self.assertEqual(self.summary(a)['positionSummary'],{'open':0,'unrealized':'0'})
