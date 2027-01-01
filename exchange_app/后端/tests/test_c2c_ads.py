"""Funded merchant ad revisions, retained order terms, recovery and escrow through the normal HTTP API."""
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier

from test_c2c_express import ExpressCase


class AdHelpers(ExpressCase):
    def detail(self,token,ad,query='',want=200):
        return self.f.api('/c2c/merchant/ads/'+ad+query,token,want=want)
    def terms(self,token,ad):
        return self.detail(token,ad)['current']
    def manage(self,token,offer,action,*,want=200,nonce=None,**args):
        return self.f.cmd(token,'ad_manage',want=want,nonce=nonce or uuid.uuid4().hex,
            **{**dict(action=action,id=offer['id'],revision=offer['revision'],expectedQuantity=offer['quantity']),**args})
    def edit(self,t,offer,*,want=200,**overrides):
        return self.manage(t,offer,'edit',want=want,**{**{k:offer[k] for k in ('price','minimum','maximum','quantity')},**overrides})
    def market(self,side='buy',channel='bank',more=''):
        return self.f.api('/c2c/market?side='+side+'&channel='+channel+more)


class MerchantAds(AdHelpers):
    def test_reprice_preserves_terms_methods_payment_deadline_and_reserved_older_orders(self):
        m,mid=self.merchant('versioned-offer')
        b,_,_=self.user('pending-buyer')
        other,_,_=self.user('other-buyer')
        ad=self.ad(m,'7',rails=('bank','wechat'))
        original_quote=self.preview(other,'10')
        old=[self.f.cmd(b,'p2p_order',ad=ad,quantity='5',channel='bank')['id'] for _ in range(2)]
        orig=self.terms(m,ad)
        self.assertEqual((orig['quantity'],orig['revision'],orig['paymentMinutes']),('40',1,15))
        self.edit(other,orig,price='8',want=404)
        updated=self.edit(m,orig,price='7.3',minimum='2',quantity='60',paymentMinutes=30,methods=['alipay','bank'],
                          payAccounts={'bank':'updated-private-bank','alipay':'updated-private-alipay'})
        self.assertEqual((updated['listing'],updated['revision'],updated['id']!=ad),(ad,2,True))
        self.assertEqual((self.wallet(m),self.wallet(m,field='held')),(830,70))
        self.place(other,original_quote,want=409)
        self.f.cmd(b,'p2p_order',ad=ad,quantity='5',channel='bank',want=422)
        self.assertIsNone(self.preview(other,'10',rail='wechat'))
        self.assertEqual(self.market()['items'][0]['paymentMinutes'],30)
        q=self.preview(other,'10',rail='alipay')
        self.assertEqual((q['price'],q['paymentMinutes'],q['ad']),('7.3',30,updated['id']))
        oid=self.place(other,q)['id']
        earlier=self.read(b,old[0]);new=self.read(other,oid)
        self.assertEqual((earlier['price'],earlier['adEdition'],earlier['payinfo'],earlier['deadline']-earlier['created']),('7',1,'private-payout-bank',900))
        self.assertEqual((new['listing'],new['adEdition'],new['deadline']-new['created'],new['payinfo']),(ad,2,1800,'updated-private-alipay'))
        self.f.cmd(b,'p2p_step',id=old[0],step='cancel')
        self.assertEqual(self.read(b,old[0])['destination'],'seller')
        self.f.cmd(b,'p2p_step',id=old[1],step='paid',payerReference='settlement-on-old-terms')
        n=uuid.uuid4().hex
        self.f.cmd(m,'p2p_step',id=old[1],step='release',nonce=n,verification=self.f.release_proof(m,old[1],n))
        self.f.cmd(other,'p2p_step',id=oid,step='cancel')
        self.assertEqual((self.wallet(m),self.wallet(m,field='held'),self.wallet(b)),(835,60,5))
        history=self.detail(m,ad)
        self.assertEqual([(r['action'],r['holdDelta']) for r in history['history']],[('edit','20'),('publish','50')])
        self.assertEqual(self.detail(self.admin,ad)['current']['owner'],mid)
        for payload in (self.detail(self.admin,ad),self.market(),self.read(self.admin,oid)):
            self.assertNotIn('updated-private',str(payload))
        for invalid in (b,self.support):self.detail(invalid,ad,want=404)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_closed_paused_and_edited_stock_have_distinct_holds_and_equal_price_requeues(self):
        m,_=self.merchant('pause-shop');n,_=self.merchant('other-shop')
        b,_,_=self.user('pause-taker')
        ad=self.ad(m,'7',stock='50');second=self.ad(n,'7')
        first=self.market(more='&limit=1');self.assertEqual(first['items'][0]['id'],ad)
        quote=self.preview(b)
        paused=self.manage(m,self.terms(m,ad),'pause')
        self.assertEqual((paused['state'],self.wallet(m),self.wallet(m,field='held')),('paused',900,0))
        self.place(b,quote,want=409)
        self.assertEqual(self.preview(b)['ad'],second)
        edited=self.edit(m,self.terms(m,ad),quantity='1000',paymentMinutes=45)
        self.manage(m,self.terms(m,ad),'resume',want=422)
        self.assertEqual(self.terms(m,ad)['revision'],3)
        edited=self.edit(m,self.terms(m,edited['id']),quantity='65')
        live=self.manage(m,self.terms(m,edited['id']),'resume')
        self.assertEqual((live['revision'],self.wallet(m),self.wallet(m,field='held')),(5,835,65))
        self.assertEqual([r['id'] for r in self.market()['items']],[second,live['id']])
        self.assertEqual([r['id'] for r in self.market(more='&limit=1&cursor='+first['next'])['items']],[second])
        self.f.stop();self.f.start()
        self.manage(m,self.terms(m,ad),'close')
        closed=self.terms(m,ad)
        self.assertEqual((closed['status'],closed['quantity'],self.wallet(m)),('closed','0',900))
        for a in ('edit','resume','pause','close'):self.manage(m,closed,a,want=409)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_sandbox_independent_drafts_or_merchant_exit_and_staff_freeze(self):
        m,mid=self.merchant('offline-bond')
        def draft(side):
            return self.f.cmd(m,'ad',side=side,status='paused',price='7',quantity='30',minimum='1',maximum='20',paymentMinutes=60,
                methods=['wechat'],payAccounts={'wechat':'private-draft'})['id']
        ask=draft('sell');bid=draft('buy')
        self.assertEqual(self.wallet(m,field='held'),0)
        online=self.manage(m,self.terms(m,bid),'resume')
        self.assertEqual(self.wallet(m,field='held'),0)
        self.assertEqual(self.market('sell','wechat')['items'][0]['id'],online['id'])
        self.f.cmd(self.admin,'user_control',target=mid,field='frozen',value=True,reason='资金复核')
        for ad in (ask,bid):
            self.assertEqual(self.detail(self.admin,ad)['history'][0]['action'],'restriction')
            self.assertEqual(self.terms(m,ad)['status'],'closed')
        self.assertEqual(self.market('sell','wechat')['items'],[])
        self.f.cmd(self.admin,'user_control',target=mid,field='frozen',value=False,reason='复核完毕')
        another=draft('sell')
        self.f.cmd(m,'merchant_exit')
        self.assertEqual(self.detail(m,another)['history'][0]['action'],'exit')
        self.assertEqual((self.wallet(m),self.wallet(m,'merchant_bond',field='held')),(1000,0))
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_lost_ad_receipt_can_be_recovered_or_fenced_without_storing_payment_details(self):
        m,mid=self.merchant('private-publisher');b,_,_=self.user('private-reader')
        fields=dict(side='sell',price='7',minimum='1',maximum='15',quantity='45',methods=['bank'],payAccounts={'bank':'for-order-parties-only'})
        query={'action':'publish','target':''}
        def probe(t,n,**body):return self.f.api('/c2c/merchant/receipt',t,{**query,**body},n)
        nonce=uuid.uuid4().hex
        self.assertEqual(probe(m,nonce)['status'],'unknown')
        self.assertEqual(probe(m,nonce,end=True)['status'],'ended')
        self.f.cmd(m,'ad',nonce=nonce,want=422,**fields)
        n=uuid.uuid4().hex;ack=self.f.cmd(m,'ad',nonce=n,**fields)
        self.assertEqual(probe(m,n,end=True)['entry'],ack)
        self.assertEqual(probe(b,n)['status'],'unknown')
        self.assertEqual(self.f.cmd(m,'ad',nonce=n,**fields),ack)
        self.assertNotIn('for-order-parties-only',str(probe(m,n)))
        self.f.api('/c2c/merchant/receipt',m,{'action':'pause','target':ack['id']},n,want=422)
        page=self.f.api('/c2c/merchant/ads?state=online',m)
        self.assertEqual(len(page['items']),1);self.assertNotIn('for-order-parties-only',str(page))
        self.f.api('/c2c/merchant/ads?owner='+mid,b,want=404)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_concurrent_editor_and_takers_cannot_overwrite_allocated_inventory(self):
        m,_=self.merchant('racing-offer')
        buyers=[self.user('racing-taker')[0] for _ in range(8)]
        ad=self.ad(m,'7',stock='40',low='1',high='40');original=self.terms(m,ad)
        quotes=[self.preview(t,'5') for t in buyers]
        gate=Barrier(10)
        def run(i):
            gate.wait(timeout=10)
            if i<8:
                return self.place(buyers[i],quotes[i],want=(200,409))
            return self.edit(m,original,quantity='60',price='7.1',want=(200,409))
        with ThreadPoolExecutor(10) as p:acks=list(p.map(run,range(10)))
        fills=[r for r in acks[:8] if 'id' in r];edits=[r for r in acks[8:] if 'id' in r]
        self.assertIn((len(fills),len(edits)),[(8,0),(0,1)])
        now=self.terms(m,ad)
        held=self.wallet(m,field='held')
        self.assertEqual(held,int(now['quantity'])+len(fills)*5)
        self.assertEqual(self.wallet(m)+held,900)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_preexisting_advertisement_preserves_its_historical_orders_after_upgrade(self):
        m,_=self.merchant('upgrade-offer');b,_,_=self.user('upgrade-buyer')
        ad=self.ad(m,'7');oid=self.f.cmd(b,'p2p_order',ad=ad,channel='bank',quantity='5')['id']
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            previous=db.execute('SELECT * FROM p2p_orders WHERE id=?',(oid,)).fetchone()
            db.executescript('DROP TRIGGER c2c_ad_enroll;DROP TABLE c2c_ad_changes;DROP TABLE c2c_ad_editions;')
        self.f.start()
        self.assertEqual(self.detail(m,ad)['history'],[])
        current=self.terms(m,ad)
        self.assertEqual((current['quantity'],current['paymentMinutes']),('45',15))
        revision=self.edit(m,current,price='7.05')
        self.assertNotEqual(revision['id'],ad)
        self.assertEqual([v['action'] for v in self.detail(m,ad)['history']],['edit','legacy'])
        self.assertEqual(self.read(b,oid)['price'],'7')
        with closing(sqlite3.connect(self.f.db)) as db,db:
            self.assertEqual(db.execute('SELECT * FROM p2p_orders WHERE id=?',(oid,)).fetchone(),previous)
            db.execute('UPDATE c2c_ad_changes SET hold_delta=3 WHERE listing=? AND revision=2',(ad,))
        report=self.audit()
        self.assertEqual(report['summary']['adDifferences'],1)
        self.assertEqual(report['items'][0]['checks'],['ad_change'])

    def test_bulk_freeze_posts_each_refund_in_balance_order_and_preserves_paid_escrow(self):
        m,mid=self.merchant('batch-holds');b,_,_=self.user('batch-customer')
        ids=[self.ad(m,'7',stock=str(q),low='1',high='10') for q in (20,26,40,15)]
        bid=self.ad(m,'7',side='buy')
        self.manage(m,self.terms(m,ids[-1]),'pause')
        order=self.f.cmd(b,'p2p_order',ad=ids[0],quantity='3',channel='bank')['id']
        self.f.cmd(b,'p2p_step',id=order,step='paid',payerReference='test-bank')
        self.assertEqual((self.wallet(m),self.wallet(m,field='held')),(814,86))
        self.f.cmd(self.admin,'user_control',target=mid,field='frozen',value=True,reason='批量冻结对账')
        self.assertEqual((self.wallet(m),self.wallet(m,field='held')),(897,3))
        self.assertEqual(self.read(b,order)['state'],'disputed')
        with closing(sqlite3.connect(self.f.db)) as db:
            rows=db.execute("""SELECT v.ref,m.free_delta,m.held_delta,m.free_after,m.held_after
                FROM c2c_ad_changes v JOIN movements m ON m.ref=v.ref WHERE v.action='restriction' ORDER BY m.seq""").fetchall()
            f,h=814*10**8,86*10**8
            self.assertEqual(sorted(x[1] for x in rows),[17*10**8,26*10**8,40*10**8])
            for _,delta,held,after,balance in rows:
                f+=delta;h-=delta
                self.assertEqual((held,after,balance),(-delta,f,h))
            self.assertEqual(db.execute("SELECT count(*),count(DISTINCT batch) FROM c2c_ad_changes WHERE action='restriction'").fetchone(),(5,1))
        for ad in ids+[bid]:self.assertEqual(self.detail(self.admin,ad)['current']['status'],'closed')
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_owner_catalog_pagination_and_compact_profiles_keep_legacy_calls_operational(self):
        m,mid=self.merchant('paged-ads');b,_,_=self.user('paged-taker')
        ids=[self.ad(m,'7',side='buy') for _ in range(4)]
        first=self.f.api('/c2c/merchant/ads?limit=2&state=online',m)
        self.assertEqual([v['id'] for v in first['items']],list(reversed(ids[2:])))
        self.edit(m,self.terms(m,first['next']),price='7.2')
        more=self.f.api('/c2c/merchant/ads?limit=2&state=online&before='+first['next'],m)
        self.assertEqual([v['id'] for v in more['items']],list(reversed(ids[:2])))
        self.assertEqual(len(self.f.api('/p2p/me',m)['ads']),4)
        for path in ('/p2p/me?c2c=paged','/me?positions=paged&c2c=paged'):
            r=self.f.api(path,m);self.assertEqual((r['ads'],r['p2p'],r['bond']['posted']),([],[],'100'))
        self.f.api('/c2c/merchant/ads?before='+ids[0],b,want=422)
        detail=self.detail(self.admin,ids[2],'?limit=1')
        self.assertEqual((detail['next'],detail['history'][0]['revision']),(2,2))
        self.assertEqual(self.detail(self.admin,ids[2],'?before=2')['history'][0]['action'],'publish')
        self.detail(m,ids[0],'?before=9801',want=422)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_restricted_bulk_catalog_stays_hidden_across_restart_unfreeze_and_failed_chunk(self):
        import time
        m,mid=self.merchant('restart-cleanup');b,_,_=self.user('restart-observer')
        original=self.ad(m,'7',stock='20',high='20')
        # Seed enough public buy quotes to span three cleanup transactions.
        with closing(sqlite3.connect(self.f.db)) as db,db:
            offers=[uuid.uuid4().hex for _ in range(325)]
            db.executemany("INSERT INTO ads VALUES(?,?,'buy',700000000,100000000,100000000,100000000,'银行卡','',1,1000)",[(a,mid) for a in offers])
            db.executemany("INSERT INTO c2c_ad_channels VALUES(?,'bank')",[(a,) for a in offers])
        last=self.ad(m,'7.3',stock='30',high='20')
        pending=self.place(b,self.preview(b))['id']
        self.assertEqual(self.wallet(m,field='held'),50)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("CREATE TRIGGER break_one_chunk BEFORE INSERT ON c2c_ad_changes WHEN NEW.action='restriction' AND NEW.ad='"+last+"' BEGIN SELECT RAISE(ABORT,'isolated interruption'); END")
        nonce=uuid.uuid4().hex
        command=dict(target=mid,field='frozen',value=True,reason='大额广告暂停测试')
        self.f.cmd(self.admin,'user_control',nonce=nonce,want=500,**command)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT COUNT(*) FROM c2c_ad_cleanup WHERE owner=?',(mid,)).fetchone(),(1,))
            self.assertEqual(db.execute("SELECT COUNT(*) FROM c2c_ad_changes WHERE action='restriction'").fetchone(),(256,))
        self.assertEqual(self.wallet(m,field='held'),40)
        self.assertEqual(self.read(b,pending)['state'],'disputed')
        self.f.cmd(self.admin,'user_control',target=mid,field='frozen',value=False,reason='解除人工冻结')
        self.assertTrue(self.f.api('/p2p/me?c2c=paged',m)['bond']['adCleanupPending'])
        self.assertTrue(self.terms(m,last)['cleanupPending'])
        self.manage(m,self.terms(m,last),'pause',want=422)
        self.f.cmd(m,'unlist',id=last,want=422)
        self.assertIsNone(self.preview(b));self.assertEqual(self.market('sell')['items'],[])
        self.assertEqual(self.f.api('/ads'),[])
        self.f.cmd(b,'p2p_order',ad=last,quantity='1',channel='bank',want=422)
        self.f.cmd(m,'ad',side='buy',quantity='1',price='7',minimum='1',maximum='1',methods=['bank'],want=422)
        self.assertEqual(self.audit()['summary']['mismatches'],0)
        self.f.stop();self.f.start()
        self.assertEqual(self.market()['items'],[])
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('DROP TRIGGER break_one_chunk')
        end=time.monotonic()+8
        while self.f.api('/p2p/me?c2c=paged',m)['bond']['adCleanupPending'] and time.monotonic()<end:time.sleep(.08)
        self.f.cmd(self.admin,'user_control',nonce=nonce,**command)
        self.assertFalse(self.me(m)['user']['frozen'])
        self.assertEqual((self.wallet(m),self.wallet(m,field='held')),(890,10))
        self.assertEqual(self.terms(m,original)['status'],self.terms(m,last)['status'])
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT COUNT(*),COUNT(DISTINCT batch) FROM c2c_ad_changes WHERE action='restriction'").fetchone(),(327,3))
            self.assertEqual(db.execute("SELECT COUNT(*) FROM c2c_ad_cleanup").fetchone(),(0,))
        self.ad(m,'7.5',stock='1',high='1')
        self.assertEqual(self.preview(b,'1')['price'],'7.5')
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_expiry_honors_each_edition_until_payment_and_returns_only_its_escrow(self):
        merchant,_=self.merchant('payment-window')
        first,_,_=self.user('short-window')
        second,_,_=self.user('long-window')
        ad=self.ad(merchant,'7',stock='12',high='12')
        def book(token,offer):
            return self.f.cmd(token,'p2p_order',ad=offer,quantity='2',channel='bank')['id']
        short=book(first,ad)
        current=self.terms(merchant,ad)
        self.edit(merchant,current,paymentMinutes=20,want=422)
        self.assertEqual(self.terms(merchant,ad)['revision'],1)
        revised=self.edit(merchant,current,paymentMinutes=60)
        long=book(second,revised['id'])
        for token,oid,window in [(first,short,900),(second,long,3600)]:
            receipt=self.read(token,oid)
            self.assertEqual(receipt['deadline']-receipt['created'],window)
        # Advance the two isolated orders equally, across only the 15-minute cutoff.
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE p2p_orders SET created=created-1000, deadline=deadline-1000 WHERE id IN (?,?)',(short,long))
        self.wait_for(lambda:self.read(first,short)['state']=='expired',seconds=6)
        self.assertEqual((self.read(first,short)['destination'],self.read(second,long)['state']),('seller','pending'))
        self.assertEqual((self.wallet(merchant),self.wallet(merchant,field='held')),(890,10))
        self.f.cmd(first,'p2p_step',id=short,step='paid',want=422)
        self.f.cmd(second,'p2p_step',id=long,step='cancel')
        self.assertEqual((self.read(second,long)['destination'],self.terms(merchant,ad)['quantity']),('ad','10'))
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_exhausted_ad_can_pause_and_restock_without_releasing_reserved_coins(self):
        merchant,_=self.merchant('exhausted-ad')
        buyer,_,_=self.user('exhausting-buyer')
        ad=self.ad(merchant,'7',stock='5',high='5')
        oid=self.place(buyer,self.preview(buyer,'5'))['id']
        empty=self.terms(merchant,ad)
        self.assertEqual((empty['quantity'],self.wallet(merchant,field='held')),('0',5))
        self.manage(merchant,empty,'pause')
        paused=self.terms(merchant,ad)
        self.manage(merchant,paused,'resume',want=422)
        self.edit(merchant,paused,quantity='3')
        self.manage(merchant,self.terms(merchant,ad),'resume')
        self.assertEqual(self.wallet(merchant,field='held'),8)
        self.f.cmd(buyer,'p2p_step',id=oid,step='cancel')
        self.assertEqual((self.read(buyer,oid)['destination'],self.wallet(merchant),self.wallet(merchant,field='held')),('seller',897,3))
        self.assertEqual(self.terms(merchant,ad)['quantity'],'3')
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_older_free_text_payment_labels_do_not_expose_payout_instructions_in_staff_or_party_history(self):
        m,_=self.merchant('legacy-instructions');b,_,_=self.user('legacy-payer')
        ad=self.f.cmd(m,'ad',side='sell',price='7',minimum='1',maximum='10',quantity='10',method='转账 private-route',payment='private-account-details')['id']
        oid=self.f.cmd(b,'p2p_order',ad=ad,quantity='2')['id']
        self.assertEqual((self.read(b,oid)['method'],self.read(b,oid)['payinfo']),('转账','private-account-details'))
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("UPDATE p2p_orders SET method='银行卡 private-old-card' WHERE id=?",(oid,))
        self.assertEqual(self.read(self.admin,oid)['method'],'银行卡')
        staff_orders=self.f.api('/staff/p2p',self.admin)
        self.assertEqual(staff_orders[0]['method'],'银行卡')
        self.assertNotIn('private-',str(self.detail(self.admin,ad)))
        self.assertNotIn('private-',str(staff_orders))
        self.f.cmd(b,'p2p_step',id=oid,step='cancel')
        for path,key in [('/c2c/orders?state=closed','items'),('/p2p/me','p2p'),('/me','p2p')]:
            closed=self.f.api(path,b)[key][0]
            self.assertEqual((closed['method'],closed['payinfo']),('银行卡',''))
            self.assertNotIn('private-',str(closed))
