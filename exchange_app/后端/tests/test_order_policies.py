"""HTTP order validity, atomic liquidity, private reports and projection regressions."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import sqlite3
import uuid
from urllib.parse import urlencode

from fixture import remove_account_stream_schema
from test_platform import PlatformCase


class OrderPolicies(PlatformCase):
    def setUp(self):
        self.accounts = []

    def funded(self, name, wallet='spot'):
        t, uid, _ = self.user(name)
        self.credit(t, 6000)
        self.move(t, wallet, 6000)
        if wallet != 'futures':
            self.credit(t, 2, native=True)
            self.move(t, wallet, 2, 'ETH')
        self.accounts.append(t)
        return t, uid

    def tearDown(self):
        for token in self.accounts:
            for order in self.me(token)['orders']:
                if order['state'] == 'open':
                    self.f.cmd(token, 'cancel_order', id=order['id'])
        super().tearDown()

    def report(self, t, oid, want=200, **params):
        return self.f.api('/orders/receipt?' + urlencode(dict(order=oid, **params)), t, want=want)

    def amend(self, t, oid, price, qty, want=200):
        r = self.report(t, oid)['detail']
        return self.f.cmd(t, 'amend_order', id=oid, price=str(price), remaining=str(qty),
                          wallet=r['wallet'], venue=r['venue'], symbol=r['symbol'],
                          expected={k: r[k] for k in ('price','quantity','remaining','revision')}, want=want)

    def test_select_exact_fill_for_chart_outside_newest_page_and_only_for_its_order(self):
        buyer,_=self.funded('fillchart-buyer')
        seller,_=self.funded('fillchart-seller')
        first=self.order(seller,'sell','.01',1999)['id']
        second=self.order(seller,'sell','.02',2001)['id']
        purchase=self.order(buyer,'buy','.03',2001)['id']
        page=self.report(buyer,purchase,limit=1)
        latest=page['items'][0]
        oldest=self.report(buyer,purchase,limit=1,before=page['next'])['items'][0]
        self.assertEqual([oldest['price'],latest['price']],['1999','2001'])
        selected=self.report(buyer,purchase,fill=oldest['seq'])
        self.assertEqual(selected['items'],[oldest])
        self.assertIsNone(selected['next'])
        self.assertEqual(self.report(seller,first,fill=oldest['seq'])['items'][0]['role'],'maker')
        self.report(seller,second,fill=oldest['seq'],want=422)
        self.report(seller,purchase,fill=oldest['seq'],want=422)
        self.report(buyer,purchase,fill=oldest['seq'],before=latest['seq'],want=422)
        self.report(buyer,purchase,fill=-1,want=422)
        self.report(None,purchase,fill=oldest['seq'],want=401)
        at=oldest['atMs']
        candles=self.f.api('/klines?source=venue-spot&symbol=ETHUSDT&interval=1s&startTime='+str(at//1000*1000)+'&endTime='+str(at//1000*1000+999)+'&limit=1')
        self.assertEqual(candles[0][0],at//1000*1000)
        self.assertLessEqual(Decimal(str(candles[0][3])),Decimal(oldest['price']))
        self.assertGreaterEqual(Decimal(str(candles[0][2])),Decimal(oldest['price']))

    def test_ioc_reports_only_executed_levels_and_releases_all_unfilled_cash(self):
        buyer, uid = self.funded('iocmargin', 'margin:ETH')
        seller, _ = self.funded('iocasks')
        self.order(seller,'sell','.04',2000)
        self.order(seller,'sell','.02',2001)
        untouched=self.order(seller,'sell','.05',2010)['id']
        ack=self.order(buyer,'buy','.09',2005,timeInForce='IOC',wallet='margin')
        self.assertEqual((ack['state'],ack['filled'],ack['remaining'],ack['timeInForce']),
                         ('expired','0.06','0.03','IOC'))
        report=self.report(buyer,ack['id'],limit=1);r=report['detail']
        self.assertEqual((report['owner'],r['wallet'],r['quantity'],r['reserve']),(uid,'margin:ETH','0.09','0'))
        latest=report['items'][0]
        self.assertEqual((latest['price'],latest['quantity'],latest['amount'],latest['role']),
                         ('2001','0.02','40.02','taker'))
        prior=self.report(buyer,ack['id'],limit=1,before=report['next'])
        self.assertEqual((prior['items'][0]['price'],prior['items'][0]['amount'],prior['next']),('2000','80',None))
        self.assertEqual(self.wallet(buyer,'margin:ETH'),Decimal('5879.98'))
        self.assertEqual(self.wallet(buyer,'margin:ETH','USDT','held'),0)
        self.assertEqual(self.wallet(buyer,'margin:ETH','ETH'),Decimal('2.06'))
        self.assertEqual(self.report(seller,untouched)['detail']['remaining'],'0.05')
        self.report(seller,ack['id'],want=422); self.report('',ack['id'],want=401)
        self.report(buyer,ack['id'],want=422,before=999999999999)
        self.f.cmd(buyer,'cancel_order',id=ack['id'],want=422)
        zero=self.order(buyer,'sell','.01',2050,timeInForce='IOC',wallet='margin')
        self.assertEqual((zero['state'],zero['filled'],zero['remaining']),('expired','0','0.01'))

    def test_fok_ignores_own_orders_and_reverts_provisional_fills_and_ledgers(self):
        buyer,_=self.funded('fokown'); seller,_=self.funded('fokexternal')
        own=self.order(buyer,'sell','.08',2001)['id']
        other=self.order(seller,'sell','.03',2000)['id']
        def facts():
            with closing(sqlite3.connect(self.f.db)) as db:
                return (db.execute('SELECT COUNT(*) FROM fills').fetchone()[0],
                        db.execute('SELECT COUNT(*) FROM account_ticks').fetchone()[0])
        before=facts()
        ack=self.order(buyer,'buy','.06',2002,timeInForce='FOK')
        self.assertEqual((ack['state'],ack['filled'],ack['remaining']),('expired','0','0.06'))
        self.assertEqual(facts(),before)
        self.assertEqual(self.report(buyer,ack['id'])['items'],[])
        self.assertEqual(self.report(seller,other)['detail']['remaining'],'0.03')
        self.assertEqual(self.report(buyer,own)['detail']['remaining'],'0.08')
        self.assertEqual(self.wallet(buyer,'spot'),6000)
        self.assertEqual(self.wallet(seller,'spot','ETH','held'),Decimal('0.03'))
        self.order(seller,'sell','.03',2002)
        success=self.order(buyer,'buy','.06',2002,timeInForce='FOK')
        self.assertEqual((success['state'],success['remaining']),('filled','0'))
        tape=self.report(buyer,success['id'])['items']
        self.assertEqual([t['amount'] for t in tape],['60.06','60'])
        self.assertEqual(self.report(buyer,own)['detail']['remaining'],'0.08')

    def test_post_only_checks_self_and_retains_policy_on_spot_amendments(self):
        a,_=self.funded('makerone');b,_=self.funded('makertwo')
        self.order(a,'sell','.03',2005)
        self.order(a,'buy','.04',2005,kind='limit_maker',want=422)
        self.order(b,'sell','.02',2001)
        original=self.order(a,'buy','.1',1995,kind='limit_maker')['id']
        self.amend(a,original,2002,'.08',422)
        self.assertEqual(self.report(a,original)['detail']['reserve'],'199.5')
        keep=self.amend(a,original,1995,'.08')
        self.assertEqual((keep['id'],keep['method'],keep['timeInForce']),(original,'keep','POST_ONLY'))
        new=self.amend(a,original,1997,'.08')
        self.assertNotEqual(original,new['id'])
        self.assertEqual(self.report(a,new['id'])['detail']['timeInForce'],'POST_ONLY')
        self.order(b,'sell','.04',1996,timeInForce='FOK')
        self.assertEqual(self.report(a,new['id'])['items'][0]['role'],'maker')
        self.assertEqual(self.wallet(a,'spot','USDT','held'),Decimal('79.88'))
        for kind, extra in [('market',{'timeInForce':'GTC'}),('limit',{'timeInForce':'GTX'}),
                            ('limit',{'timeInForce':None}),('limit_maker',{'timeInForce':'IOC'})]:
            self.order(a,'buy','.02',2000,kind=kind,want=422,**extra)

    def test_perpetual_gtx_crossing_amend_cancels_with_old_fills_and_no_new_trade(self):
        a,_=self.funded('gtxlong','futures');b,_=self.funded('gtxshort','futures')
        k=dict(venue='perp',sym='SOL',leverage=5)
        self.order(a,'buy','1',99,kind='limit_maker',want=422,**k)
        oid=self.order(a,'buy','2',99,timeInForce='GTX',**k)['id']
        self.order(b,'sell','.25',99,timeInForce='IOC',**k)
        self.order(b,'sell','.4',101,timeInForce='GTX',**k)
        self.order(a,'buy','.5',101,timeInForce='GTX',want=422,**k)
        edited=self.amend(a,oid,101,'1.5')
        self.assertEqual([edited[k] for k in ('id','state','filledBefore','filled','remaining','reserveAfter','timeInForce')],
                         [oid,'cancelled','0.25','0','1.5','0','POST_ONLY'])
        report=self.report(a,oid)
        self.assertEqual(report['detail']['filled'],'0.25')
        self.assertEqual([x['quantity'] for x in report['items']],['0.25'])
        self.assertEqual(self.wallet(a,'futures','USDT','held'),Decimal('4.95'))

    def test_failed_fok_cannot_trigger_a_conditional_order_or_transfer_margin(self):
        a,uid=self.funded('fokplan','futures');b,_=self.funded('fokpair','futures')
        buyer,_=self.funded('fokperp','futures')
        k=dict(venue='perp',sym='BTC',leverage=5)
        self.order(a,'buy','.02',60000,**k);self.order(b,'sell','.02',60000,**k)
        cid=next(r['id'] for r in self.me(a)['contracts'] if r['buyer']==uid)
        self.f.cmd(a,'position_exit',contract=cid,symbol='BTC',workingType='contract',sizeMode='fixed',
                   quantity='0.01',expectedLatest=None,takeProfit={'trigger':'60500','execution':'limit','price':'60500'})
        self.order(buyer,'sell','.03',60501,**k)
        maker=self.order(b,'sell','.01',60500,**k)['id']
        killed=self.order(buyer,'buy','.03',60501,timeInForce='FOK',**k)
        self.assertEqual(killed['state'],'expired')
        plan=lambda:self.f.api('/positions/risk?symbol=BTCUSDT&selected='+cid,a)['exitPlan']
        self.assertEqual(plan()['state'],'armed')
        self.assertEqual(self.report(b,maker)['detail']['remaining'],'0.01')
        self.assertEqual(self.report(buyer,killed['id'])['items'],[])
        self.assertEqual(self.me(buyer)['contracts'],[])
        self.order(b,'sell','.02',60501,**k)
        confirmed=self.order(buyer,'buy','.03',60501,timeInForce='FOK',**k)
        self.assertEqual((confirmed['filled'],plan()['state']),('0.03','triggered'))

    def test_read_only_lookup_history_paging_nonce_retry_and_restart(self):
        a,uid=self.funded('tifquery');b,_=self.funded('tifother')
        body=dict(kind='order',venue='spot',symbol='ETH',type='limit',side='buy',price='1990',quantity='0.01',timeInForce='IOC')
        nonce=uuid.uuid4().hex
        def lookup(t,body=body,want=200):return self.f.api('/orders/receipt',t,data=body,nonce=nonce,want=want)
        self.assertEqual(lookup(a),{'owner':uid,'item':None})
        def send(_):return self.f.api('/command',a,data=body,nonce=nonce)
        with ThreadPoolExecutor(max_workers=6) as pool: replies=list(pool.map(send,range(6)))
        self.assertTrue(all(r==replies[0] for r in replies))
        first=replies[0]; self.assertEqual(lookup(a)['item'],first)
        self.assertIsNone(lookup(b)['item']);lookup(a,{**body,'price':'2000'},422);lookup('',want=401)
        second=self.order(a,'sell','.04',2050,kind='limit_maker')
        self.f.stop();self.f.start()
        self.assertEqual(lookup(a)['item'],first)
        page=self.f.api('/orders/history?limit=1',a);self.assertEqual((page['owner'],page['items'][0]['id']),(uid,second['id']))
        old=self.f.api('/orders/history?limit=1&before='+page['next'],a)
        self.assertEqual((old['items'][0]['id'], old['next']),(first['id'],None))
        self.assertEqual(self.f.api('/orders/history',b)['items'],[])
        self.f.api('/orders/history',want=401);self.f.api('/orders/history?limit=0',a,want=422)
        self.f.api('/orders/history?before=-1',a,want=422)

    def test_competing_fok_buyers_never_split_the_last_maker_between_them(self):
        a,_=self.funded('fokrace');b,_=self.funded('fokbook')
        oid=self.order(b,'sell','.12',2002)['id']
        with ThreadPoolExecutor(max_workers=16) as pool:
            results=list(pool.map(lambda _:self.order(a,'buy','.05',2003,timeInForce='FOK'),range(16)))
        self.assertEqual(sorted(x['filled'] for x in results),['0']*14+['0.05']*2)
        self.assertEqual(self.report(b,oid)['detail']['remaining'],'0.02')
        self.assertEqual(self.wallet(a,'spot','ETH'),Decimal('2.10'))
        self.assertEqual(self.wallet(a,'spot','USDT'),Decimal('5799.8'))
        self.assertTrue(all(self.report(a,r['id'])['detail']['reserve']=='0' for r in results))

    def test_confirmed_chart_reference_is_durable_and_never_changes_matching_price(self):
        buyer,_=self.funded('chartticket');seller,_=self.funded('chartticks')
        maker=self.order(seller,'sell','.04',2000)['id']
        ref=dict(source='venue-spot', interval='15m',openTime=1709164800000,
                 field='high',symbol='ETHUSDT',price='2003')
        for change in [dict(symbol='BTCUSDT'),dict(field='best'),dict(source='venue-perp'),
                       dict(interval='1q'),dict(price='2002'),dict(openTime=9999999999999000)]:
            self.order(buyer,'buy','.04',2003,timeInForce='FOK',chartPrice={**ref,**change},want=422)
        self.assertEqual(self.report(seller,maker)['detail']['remaining'],'0.04')
        nonce=uuid.uuid4().hex
        r=self.order(buyer,'buy','.04',2003,timeInForce='FOK',chartPrice=ref,nonce=nonce)
        self.assertEqual(r['chartPrice'],ref)
        self.f.stop();self.f.start()
        self.assertEqual(self.order(buyer,'buy','.04',2003,timeInForce='FOK',chartPrice=ref,nonce=nonce),r)
        record=self.report(buyer,r['id']);self.assertEqual(record['detail']['chartPrice'],ref)
        self.assertEqual((record['items'][0]['price'],record['items'][0]['amount']),('2000','80'))
        self.assertEqual(self.wallet(buyer,'spot'),5920)
        self.assertNotIn('chartPrice',self.report(seller,maker)['detail'])

    def test_private_history_reaches_beyond_account_snapshot_and_handles_new_orders_between_pages(self):
        owner,uid=self.funded('pasttickets')
        placed=[self.order(owner,'buy','.01',1900,timeInForce='IOC')['id'] for _ in range(155)]
        self.assertNotIn(placed[0],{r['id'] for r in self.me(owner)['orders']})
        visited=[];before=''
        while True:
            page=self.f.api('/orders/history?limit=19'+('&before='+before if before else ''),owner)
            self.assertEqual(page['owner'],uid)
            visited.extend(r['id'] for r in page['items'])
            if not before:self.order(owner,'buy','.01',1900,timeInForce='IOC')
            before=page['next']
            if not before:break
        self.assertEqual(visited,list(reversed(placed)))
        self.assertEqual(self.report(owner,placed[0])['detail']['state'],'expired')
        with closing(sqlite3.connect(self.f.db)) as db:
            plan=db.execute('EXPLAIN QUERY PLAN SELECT * FROM orders WHERE uid=? AND seq<? ORDER BY seq DESC LIMIT 20',(uid,100)).fetchall()
            self.assertTrue(any('orders_owner_seq' in r[-1] for r in plan),plan)


class LegacyPolicy(PlatformCase):
    def test_upgrade_keeps_existing_order_kinds_and_account_balances(self):
        a,_,_=self.user('policyupgrade');b,_,_=self.user('policycounter')
        self.credit(a,1000);self.move(a,'spot',1000)
        self.credit(b,1,native=True);self.move(b,'spot',1,'ETH')
        prior=self.order(b,'sell','.2',2000)['id']
        market=self.order(a,'buy','.1',2000,kind='market')['id']
        self.f.stop()
        try:
            with closing(sqlite3.connect(self.f.db)) as db,db:
                remove_account_stream_schema(db)
                db.execute('ALTER TABLE orders DROP COLUMN time_in_force')
                db.execute('ALTER TABLE order_amendments DROP COLUMN time_in_force')
                db.execute('DROP TABLE order_chart_origins')
        finally:self.f.start()
        self.assertEqual(self.f.api('/orders/receipt?order='+prior,b)['detail']['timeInForce'],'GTC')
        self.assertEqual(self.f.api('/orders/receipt?order='+market,a)['detail']['timeInForce'],'IOC')
        self.assertEqual(self.wallet(a,'spot'),800)
        self.f.cmd(b,'cancel_order',id=prior)
