"""Real HTTP quotes, device-bound checkout, escrow finality and migration on isolated ledgers."""
import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier

from fixture import Instance
from test_platform import PlatformCase


class ExpressCase(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f=Instance(sandbox=self.sandbox).__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.admin=self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        self.support=self.f.api('/login',data=self.f.staff['客服坐席'])['token']

    def merchant(self,label,bond=100):
        token,uid,_=self.user(label)
        if self.sandbox:self.f.cmd(token,'sandbox_fund')
        else:self.credit(token,1000)
        self.f.cmd(token,'merchant_apply')
        self.f.cmd(self.admin,'merchant_review',target=uid,decision='approved',required=str(bond),reason='快捷交易测试')
        self.f.cmd(token,'merchant_pledge',quantity=str(bond))
        return token,uid

    def ad(self,token,price,side='sell',stock='50',low='1',high='20',rails=('bank',)):
        return self.f.cmd(token,'ad',price=price,side=side,minimum=low,maximum=high,quantity=stock,
            methods=list(rails),payAccounts={r:'private-payout-'+r for r in rails})['id']

    def preview(self,token,qty='10',unit='USDT',side='buy',rail='bank',want=200):
        return self.f.api('/c2c/express/quote',token,dict(amount=qty,unit=unit,side=side,channel=rail),want=want).get('quote')

    def place(self,token,q,*,nonce=None,want=200,**extra):
        return self.f.cmd(token,'p2p_order',nonce=nonce or uuid.uuid4().hex,want=want,
            **{**dict(ad=q['ad'],quantity=q['quantity'],expectedPrice=q['price'],channel=q['channel'],expressQuote=q['proof']),**extra})

    def read(self,token,oid,want=200):return self.f.api('/c2c/orders/'+oid,token,want=want)
    def audit(self):return self.f.api('/c2c/reconciliation',self.admin)


class OfflineExpress(ExpressCase):
    def test_best_whole_offer_rounding_limits_real_transfer_and_different_roles(self):
        m,mid=self.merchant('express-shop');n,nid=self.merchant('express-shop')
        buyer,bid,_=self.user('express-buyer');self.credit(buyer,50)
        self.ad(n,'6',stock='2',high='2')
        self.ad(m,'6.5',rails=('wechat',))
        first=self.ad(m,'7.13',rails=('bank','alipay'));self.ad(n,'7.13')
        self.ad(n,'7.50')
        q=self.preview(buyer,'71.30','CNY')
        self.assertEqual((q['ad'],q['merchant'],q['nick'],q['quantity'],q['fiat'],q['price']),(first,mid,'express-shop','10','71.3','7.13'))
        self.assertNotIn('private-payout',str(q));self.assertNotIn('@customer',str(q))
        self.assertNotEqual(self.preview(m)['merchant'],mid)
        self.assertEqual(self.preview(buyer,rail='wechat')['price'],'6.5')
        self.assertEqual(self.preview(buyer,rail='alipay')['ad'],first)
        self.preview('',want=401);self.preview(self.support,want=422)
        self.preview(buyer,'0.001','CNY',want=422);self.preview(buyer,'0.0000001',want=422)
        self.preview(buyer,rail='unknown',want=422)
        self.assertIsNone(self.preview(buyer,'32'))
        self.place(n,q,want=422)
        self.place(buyer,q,channel='alipay',want=422)
        self.place(buyer,q,quantity='9',want=422)
        self.place(buyer,q,expectedPrice='7.12',want=422)
        self.place(buyer,q,expressQuote=q['proof'][:17]+'.'+q['proof'][18:],want=422)
        oid=self.place(buyer,q)['id']
        receipt=self.read(buyer,oid)
        self.assertEqual((receipt['method'],receipt['payinfo'],receipt['express']['id']),('银行卡','private-payout-bank',q['id']))
        self.assertEqual((receipt['express']['unit'],receipt['express']['amount']),('CNY','71.3'))
        self.assertNotIn('proof',json.dumps(receipt))
        self.read(n,oid,404);self.read(self.support,oid,404)
        self.assertEqual(self.read(self.admin,oid)['payinfo'],'')
        self.f.cmd(buyer,'p2p_step',id=oid,step='paid',payerReference='bank-test-external')
        nonce=uuid.uuid4().hex
        self.f.cmd(m,'p2p_step',id=oid,step='release',verification=self.f.release_proof(m,oid,nonce),nonce=nonce)
        self.assertEqual(self.wallet(buyer),Decimal('60'))
        self.ad(n,'7.2',side='buy',rails=('wechat',));self.ad(m,'7.3',side='buy',rails=('wechat',))
        sell=self.preview(buyer,'36.50','CNY','sell','wechat')
        self.assertEqual((sell['merchant'],sell['quantity'],sell['fiat']),(mid,'5','36.5'))
        self.place(buyer,sell,want=422)
        sold=self.place(buyer,sell,payment='private-personal-wechat')['id']
        self.assertEqual((self.wallet(buyer),self.wallet(buyer,field='held')),(Decimal('55'),Decimal('5')))
        self.assertEqual(self.read(m,sold)['payinfo'],'private-personal-wechat')
        self.f.cmd(m,'p2p_step',id=sold,step='cancel')
        self.assertEqual(self.wallet(buyer),Decimal('60'))
        self.assertEqual((self.audit()['summary']['expressOrders'],self.audit()['summary']['mismatches']),(2,0))

    def test_cent_boundaries_best_eligible_price_and_large_integer_precision(self):
        m,_=self.merchant('rounding');buyer,_,_=self.user('rounding-buyer')
        self.ad(m,'12000',stock='.0001',low='.000001',high='.0001')
        self.assertIsNone(self.preview(buyer,'.03','CNY'))
        winner=self.ad(m,'15000',stock='.0001',low='.000001',high='.0001')
        q=self.preview(buyer,'.03','CNY')
        self.assertEqual((q['ad'],q['quantity'],q['fiat']),(winner,'0.000002','0.03'))
        clip=self.ad(m,'7',stock='0.999999',low='0.99',high='0.999999',rails=('wechat',))
        q=self.preview(buyer,'7','CNY','buy','wechat')
        self.assertEqual((q['ad'],q['quantity'],q['fiat']),(clip,'0.999999','7'))
        maximum=self.ad(m,'999999999.99',stock='1',low='1',high='1',rails=('alipay',))
        q=self.preview(buyer,'999999999.99','CNY','buy','alipay')
        self.assertEqual((q['ad'],q['quantity'],q['fiat']),(maximum,'1','999999999.99'))
        oid=self.place(buyer,q)['id'];self.assertEqual(self.read(buyer,oid)['fiat'],'999999999.99')
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_change_of_device_inventory_or_bond_requires_new_quote(self):
        m,mid=self.merchant('express-stock')
        taker,uid,creds=self.user('stock-taker')
        other,_,_=self.user('stock-other')
        ad=self.ad(m,'7',stock='12',high='12')
        q=self.preview(taker);r=self.preview(other)
        self.place(other,r)
        self.place(taker,q,want=409);self.assertIsNone(self.preview(taker))
        fresh=self.preview(taker,'2')
        device=uuid.uuid4().hex+uuid.uuid4().hex
        new=self.f.api('/login',data={**creds,**self.f.email_proof('device',creds,device)},device=device)['token']
        self.place(taker,fresh,want=401)
        body=dict(kind='p2p_order',ad=ad,channel='bank',expectedPrice='7',quantity='2',expressQuote=fresh['proof'])
        self.f.api('/command',new,body,uuid.uuid4().hex,want=422,device=device)
        q=self.preview(other,'2')
        self.f.cmd(self.admin,'user_control',target=mid,field='frozen',value=True,reason='快捷通道担保复核')
        self.assertIsNone(self.preview(other,'2'))
        self.place(other,q,want=409)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_channel_books_follow_whole_order_stock_and_restore_original_priority(self):
        m,_=self.merchant('channel-first')
        n,nid=self.merchant('channel-second')
        b,_,_=self.user('channel-taker')
        first=self.ad(m,'7',stock='10',low='6',high='10',rails=('bank','wechat'))
        second=self.ad(n,'7',stock='20',high='20',rails=('bank','wechat'))
        def check(rail,expected):
            page=self.f.api('/c2c/market?side=buy&unit=USDT&amount=6&channel='+rail)
            self.assertEqual([r['id'] for r in page['items']],expected)
            q=self.preview(b,'6',rail=rail)
            self.assertEqual(q and q['ad'],expected[0] if expected else None)
        check('wechat',[first,second])
        oid=self.place(b,self.preview(b,'6'))['id']
        check('bank',[second]);check('wechat',[second])
        self.f.cmd(b,'p2p_step',id=oid,step='cancel')
        check('bank',[first,second])
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('PRAGMA foreign_keys=ON')
            db.execute("UPDATE c2c_ad_channels SET channel='alipay' WHERE ad=? AND channel='wechat'",(first,))
        check('wechat',[second]);check('alipay',[first])
        self.f.cmd(m,'unlist',id=first)
        check('bank',[second]);check('alipay',[])
        self.f.cmd(self.admin,'user_control',target=nid,field='frozen',value=True,reason='通道账本测试')
        check('bank',[]);check('wechat',[])
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_existing_channel_catalog_backfills_and_staff_can_trace_each_discrepancy(self):
        merchant,mid=self.merchant('channel-old')
        b,_,_=self.user('old-book-customer')
        a=self.ad(merchant,'7',rails=('bank','wechat'))
        self.ad(merchant,'8',side='buy',rails=('bank','alipay'))
        retired=self.ad(merchant,'6')
        self.f.cmd(merchant,'unlist',id=retired)
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.executescript('DROP TABLE c2c_quote_book')
        self.f.start()
        self.assertEqual(self.preview(b,rail='wechat')['ad'],a)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            self.assertEqual(db.execute('SELECT COUNT(*) FROM c2c_quote_book').fetchone(),(4,))
            for name,direction,side in [('c2c_quote_asks','ASC','sell'),('c2c_quote_bids','DESC','buy')]:
                plan=db.execute('EXPLAIN QUERY PLAN SELECT ad FROM c2c_quote_book WHERE channel=? AND side=? ORDER BY price '+direction+',queue_seq ASC LIMIT 1',('bank',side)).fetchall()
                self.assertIn(name,str(plan));self.assertNotIn('TEMP B-TREE',str(plan))
            db.execute("DELETE FROM c2c_quote_book WHERE ad=? AND channel='bank'",(a,))
            db.execute("UPDATE c2c_quote_book SET queue_seq=queue_seq+5 WHERE ad=? AND channel='wechat'",(a,))
            db.execute("INSERT INTO c2c_quote_book SELECT id,'bank',side,price,rowid FROM ads WHERE id=?",(retired,))
        report=self.audit()
        self.assertEqual((report['summary']['channelBookDifferences'],report['summary']['mismatches']),(3,3))
        differences={(r['ad'],r['channel'],r['user']) for r in report['items'] if r['checks']==['channel_quote_book']}
        self.assertEqual(differences,{(a,'bank',mid),(a,'wechat',mid),(retired,'bank',mid)})


class SandboxExpress(ExpressCase):
    sandbox=True

    def customer(self,label):
        token,uid,_=self.user(label);self.f.cmd(token,'sandbox_fund');return token,uid

    def test_parallel_nonces_open_limit_and_three_fiat_rails(self):
        merchant,_=self.merchant('express-payments')
        buyer,uid=self.customer('express-client')
        ad=self.ad(merchant,'7',stock='80',high='30',rails=('bank','wechat','alipay'))
        def race(payloads):
            gate=Barrier(len(payloads))
            def send(item):
                q,nonce=item;gate.wait(10)
                try:return self.place(buyer,q,nonce=nonce)
                except AssertionError as error:
                    if 'got 409' not in str(error) and 'got 422' not in str(error):raise
                    return None
            with ThreadPoolExecutor(len(payloads)) as pool:return list(pool.map(send,payloads))
        q=self.preview(buyer)
        n=uuid.uuid4().hex;acks=race([(q,n)]*5)
        self.assertTrue(all(x==acks[0] for x in acks))
        first=acks[0]['id']
        self.assertEqual(self.f.api('/c2c/operations/receipt',buyer,{'action':'create','target':ad},n)['order'],first)
        self.assertEqual(race([(q,uuid.uuid4().hex) for _ in range(5)]),[None]*5)
        quotes=[self.preview(buyer,rail='wechat') for _ in range(8)]
        rest=[a for a in race([(v,uuid.uuid4().hex) for v in quotes]) if a]
        self.assertEqual(len(rest),1);second=rest[0]['id']
        self.preview(buyer,rail='alipay',want=422)
        def settle(oid):
            self.f.cmd(buyer,'sandbox_pay',id=oid)
            nonce=uuid.uuid4().hex
            self.f.cmd(merchant,'p2p_step',id=oid,step='release',verification=self.f.release_proof(merchant,oid,nonce),nonce=nonce)
            r=self.read(buyer,oid)
            self.assertTrue(r['payment']['reference'] and r['state']=='filled')
        settle(first);settle(second)
        third=self.place(buyer,self.preview(buyer,rail='alipay'))['id'];settle(third)
        self.assertEqual(self.wallet(buyer),1030)
        self.assertEqual(self.audit()['summary']['mismatches'],0)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            self.assertEqual(db.execute('SELECT COUNT(*) FROM c2c_open_takers WHERE uid=?',(uid,)).fetchone(),(0,))
            self.assertEqual(dict(db.execute('SELECT channel,COUNT(*) FROM c2c_express_orders GROUP BY channel')),dict(bank=1,wechat=1,alipay=1))
            self.assertEqual(db.execute('SELECT remaining FROM ads WHERE id=?',(ad,)).fetchone(),(50*10**8,))
            db.execute("UPDATE c2c_express_orders SET requested=requested+1 WHERE order_id=?",(third,))
        self.assertEqual(self.audit()['summary']['expressDifferences'],1)

    def test_old_manual_orders_backfill_active_taker_without_counting_the_merchant(self):
        m,mid=self.merchant('index-service')
        b,uid=self.customer('index-client')
        n,_=self.merchant('index-other')
        ad=self.ad(m,'7');self.ad(n,'8')
        orders=[self.f.cmd(b,'p2p_order',ad=ad,quantity='2',channel='bank')['id'] for _ in range(2)]
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.executescript('DROP TRIGGER c2c_active_taker_insert;DROP TRIGGER c2c_active_taker_state;DROP TABLE c2c_open_takers;DROP TABLE c2c_express_orders;')
        self.f.start();self.preview(b,want=422)
        self.assertEqual(self.preview(m)['price'],'8')
        self.f.cmd(b,'p2p_step',id=orders[0],step='cancel')
        self.assertEqual(self.preview(b)['ad'],ad)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            self.assertEqual(db.execute('SELECT uid,order_id FROM c2c_open_takers').fetchall(),[(uid,orders[1])])
            db.execute('DELETE FROM c2c_open_takers WHERE order_id=?',(orders[1],))
        self.assertEqual(self.audit()['summary']['activeTakerDifferences'],1)

    def test_expiry_does_not_reserve_funds_and_committed_retries_outlive_quote(self):
        m,_=self.merchant('expiry-shop');b,_=self.customer('expiry-client')
        ad=self.ad(m,'7')
        old=self.preview(b);valid=self.preview(b);nonce=uuid.uuid4().hex
        self.f.stop();self.f.start()
        booked=self.place(b,valid,nonce=nonce)
        deadline=max(old['expires'],valid['expires'])/1000
        time.sleep(max(0,deadline-time.time())+.1)
        self.place(b,old,want=409)
        self.assertEqual(self.place(b,valid,nonce=nonce),booked)
        self.assertEqual(self.wallet(b),1000)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT remaining FROM ads WHERE id=?',(ad,)).fetchone(),(40*10**8,))
            self.assertEqual(db.execute('SELECT COUNT(*) FROM p2p_orders').fetchone(),(1,))
        self.assertEqual(self.audit()['summary']['mismatches'],0)
