"""Chart-order amendments through the authenticated matching, risk and ledger entry points."""
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode
from fixture import remove_account_stream_schema, remove_scaled_schema
from test_platform import PlatformCase

class Amendments(PlatformCase):
    def setUp(self):
        self.users=[]

    def funded(self,name,wallet='spot'):
        token,uid,_=self.user(name)
        self.credit(token,6000);self.move(token,wallet,6000)
        if wallet in ('spot','margin:ETH'):
            self.credit(token,2,native=True);self.move(token,wallet,2,'ETH')
        self.users.append(token)
        return token,uid

    def tearDown(self):
        for t in self.users:
            for r in self.me(t)['orders']:
                if r['state']=='open':self.f.cmd(t,'cancel_order',id=r['id'])
        super().tearDown()

    def current(self,t,oid):
        return next(o for o in self.me(t)['orders'] if o['id']==oid)
    def edit(self,token,snapshot,left,price,**args):
        return self.f.cmd(token,'amend_order',id=snapshot['id'],venue=snapshot['venue'],symbol=snapshot['symbol'],
            wallet=snapshot['wallet'],remaining=str(left),price=str(price),expected={'revision':snapshot['edit_revision'],
            'price':snapshot['price'],'remaining':snapshot['remaining'],'quantity':snapshot['quantity']},**args)
    def history(self,token,**params):
        return self.f.api('/orders/amendments?'+urlencode(params),token)
    def fills(self,token,revision,want=200,**params):
        return self.f.api('/orders/amendments/fills?'+urlencode(dict(revision=revision,**params)),token,want=want)

    def test_spot_reduce_keeps_time_priority_and_replacement_creates_a_new_order(self):
        a,_=self.funded('edita');b,_=self.funded('editb');seller,_=self.funded('edits')
        oid=self.order(a,'buy','.30',2000)['id'];other=self.order(b,'buy','.2',2000)['id']
        self.order(seller,'sell','.02',2000)
        keep=self.edit(a,self.current(a,oid),'.18',2000)
        self.assertEqual([keep[k] for k in ('method','originalId','id','quantity','filledBefore','reserveBefore','reserveAfter')],
                         ['keep',oid,oid,'0.2','0.02','560','360'])
        self.order(seller,'sell','.10',2000)
        self.assertEqual(self.current(a,oid)['remaining'],'0.08')
        self.assertEqual(self.current(b,other)['remaining'],'0.2')
        replacement=self.edit(a,self.current(a,oid),'.13',2000)
        self.assertEqual(replacement['method'],'replace');self.assertNotEqual(replacement['id'],oid)
        self.order(seller,'sell','.21',2000)
        self.assertEqual(self.current(b,other)['state'],'filled')
        self.assertEqual(self.current(a,replacement['id'])['remaining'],'0.12')
        self.assertEqual(self.current(a,oid)['state'],'cancelled')
        self.assertEqual(self.wallet(a,'spot','USDT','held'),Decimal(240))
        self.assertEqual(self.f.api('/depth?source=venue-spot&symbol=ETHUSDT')['bids'],[['2000','0.12']])
        self.assertEqual([r['method'] for r in self.history(a,order=oid)['items']],['replace','keep'])
        self.assertEqual(self.history(a,order=replacement['id'])['items'],[replacement])
        self.assertEqual(self.history(b,order=oid)['items'],[])

    def test_reprice_executes_two_levels_and_rejected_or_duplicate_commands_preserve_balances(self):
        buyer,uid=self.funded('editrisk','margin:ETH');seller,_=self.funded('editask')
        oid=self.order(buyer,'buy','.1',1990,wallet='margin')['id']
        self.order(seller,'sell','.04',2000);self.order(seller,'sell','.03',2005)
        before=self.current(buyer,oid)
        for p,q in [(1990,'10'),(1990,'.00001'),(1990,'.1'),(2700,'.1'),(2000.001,'.1')]:
            self.edit(buyer,before,q,p,want=422)
        self.edit(seller,before,'.08',2005,want=422)
        self.assertEqual(self.history(buyer)['items'],[])
        self.assertEqual(self.wallet(buyer,'margin:ETH','USDT','held'),Decimal(199))
        nonce=uuid.uuid4().hex
        receipt=self.edit(buyer,before,'.09',2005,nonce=nonce)
        self.assertEqual((receipt['filled'],receipt['remaining'],receipt['reserveAfter']),('0.07','0.02','40.1'))
        self.assertTrue(receipt['fillDetails'])
        self.assertEqual(self.edit(buyer,before,'.09',2005,nonce=nonce),receipt)
        self.edit(buyer,before,'.08',2005,nonce=nonce,want=422)
        self.f.stop();self.f.start()
        self.assertEqual(self.edit(buyer,before,'.09',2005,nonce=nonce),receipt)
        self.assertEqual(self.history(buyer)['items'],[receipt])
        trades=self.fills(buyer,receipt['revision'])
        self.assertEqual((trades['owner'],trades['order'],trades['revision'],trades['next']),(uid,receipt['id'],receipt['revision'],None))
        self.assertEqual([(f['price'],f['quantity'],f['amount'],f['role']) for f in trades['items']],
                         [('2005','0.03','60.15','taker'),('2000','0.04','80','taker')])
        self.assertEqual(self.wallet(buyer,'margin:ETH','ETH'),Decimal('2.07'))
        self.assertEqual(self.wallet(buyer,'margin:ETH','USDT'),Decimal('5819.75'))
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=True,reason='改单冻结联调')
        self.edit(buyer,self.current(buyer,receipt['id']),'.01',1990,want=403)
        self.assertEqual(self.history(buyer)['items'],[receipt])

    def test_futures_requeues_reductions_preserves_order_id_and_fills(self):
        first,_=self.funded('editf1','futures');second,_=self.funded('editf2','futures');seller,_=self.funded('editf3','futures')
        k=dict(venue='perp',sym='SOL',leverage=2)
        oid=self.order(first,'buy','2',100,**k)['id']
        bid=self.order(second,'buy','1',100,**k)['id']
        r=self.edit(first,self.current(first,oid),'1.5',100)
        self.assertEqual((r['method'],r['id'],r['reserveAfter']),('requeue',oid,'75'))
        self.order(seller,'sell','1.25',100,**k)
        self.assertEqual(self.current(second,bid)['state'],'filled')
        old=self.current(first,oid); self.assertEqual(old['remaining'],'1.25')
        self.order(seller,'sell','.3',101,**k)
        r=self.edit(first,old,'1',101)
        self.assertEqual((r['id'],r['filledBefore'],r['filled'],r['quantity'],r['remaining']), (oid,'0.25','0.3','1.25','0.7'))
        self.assertEqual(r['reserveAfter'],'35.35')
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT taker_side,quantity,price FROM fills WHERE buy=? ORDER BY seq',(oid,)).fetchall(),
                             [('sell',25000000,10000000000),('buy',30000000,10100000000)])
        self.assertEqual(self.f.api('/depth?source=venue-perp&symbol=SOLUSDT')['bids'],[['101','0.7']])
        self.assertEqual(self.history(first,order=oid)['items'][0],r)

    def test_reduce_only_excludes_own_reservation_and_enforces_remaining_capacity(self):
        a,uid=self.funded('editclose','futures');b,_=self.funded('editshort','futures');buyer,_=self.funded('editmatch','futures')
        k=dict(venue='perp',sym='ETH',leverage=5)
        self.order(a,'buy','.5',2000,**k);self.order(b,'sell','.5',2000,**k)
        cid=next(x['id'] for x in self.me(a)['contracts'] if x['buyer']==uid)
        close=self.order(a,'sell','.3',2050,intent='close',contract=cid,**k)['id']
        other=self.order(a,'sell','.1',2090,intent='close',contract=cid,**k)['id']
        old=self.current(a,close);self.edit(a,old,'.4001',2010,want=422)
        self.order(buyer,'buy','.4',2010,**k)
        out=self.edit(a,old,'.4',2010)
        self.assertEqual([out[k] for k in ['id','filled','state','reserveBefore','reserveAfter','intent']],[close,'0.4','filled','0','0','close'])
        self.assertEqual([(f['quantity'],f['role']) for f in self.fills(a,out['revision'])['items']],[('0.4','taker')])
        self.assertEqual(self.current(a,other)['remaining'],'0.1')
        lot=self.f.api('/positions/risk?symbol=ETHUSDT&selected='+cid,a)['selected']
        self.assertEqual((lot['quantity'],lot['closeable']),('0.1','0'))

    def test_same_queue_anchor_orders_multiple_amendments_by_their_acceptance_sequence(self):
        a,_=self.funded('edittimea','futures');b,_=self.funded('edittimeb','futures')
        c,_=self.funded('edittimec','futures');maker,_=self.funded('edittimed','futures')
        k=dict(venue='perp',sym='BNB',leverage=2)
        first,second,third=[self.order(t,'buy','.5',400,**k)['id'] for t in (a,b,c)]
        self.edit(a,self.current(a,first),'.7',400)
        self.edit(b,self.current(b,second),'.6',400)
        self.edit(a,self.current(a,first),'.65',400)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT COUNT(DISTINCT queue_anchor) FROM orders WHERE id IN (?,?)',(first,second)).fetchone(),(1,))
        incoming=self.order(maker,'sell','1.2',400,**k)['id']
        with closing(sqlite3.connect(self.f.db)) as db,db:
            self.assertEqual(db.execute('SELECT buy FROM fills WHERE sell=? ORDER BY seq',(incoming,)).fetchall(),[(third,),(second,),(first,)])
            db.execute('UPDATE orders SET amend_count=9999 WHERE id=?',(first,))
        self.edit(a,self.current(a,first),'.4',400,want=422)
        self.assertEqual(self.current(a,first)['remaining'],'0.55')

    def test_repriced_partial_order_and_conditional_child_share_one_settlement(self):
        a,uid=self.funded('editplan','futures');b,_=self.funded('editpair','futures')
        bidder,_=self.funded('editouter','futures');seller,_=self.funded('editprint','futures')
        k=dict(venue='perp',sym='BTC',leverage=10)
        self.order(a,'buy','.05',60000,**k);self.order(b,'sell','.05',60000,**k)
        lot=next(r['id'] for r in self.me(a)['contracts'] if r['buyer']==uid)
        self.f.cmd(a,'position_exit',symbol='BTC',contract=lot,workingType='contract',sizeMode='fixed',quantity='0.02',
                   expectedLatest=None,takeProfit={'execution':'limit','trigger':'60500','price':'60500'})
        oid=self.order(bidder,'buy','.05',59900,**k)['id']
        self.order(seller,'sell','.01',59900,**k)
        self.order(seller,'sell','.01',60500,**k)
        r=self.edit(bidder,self.current(bidder,oid),'.04',60500)
        self.assertEqual((r['filledBefore'],r['filled'],r['remaining'],r['quantity']),('0.01','0.03','0.01','0.05'))
        plan=self.f.api('/positions/risk?symbol=BTCUSDT&selected='+lot,a)['exitPlan']
        self.assertEqual((plan['state'],plan['order']['filled']),('triggered','0.02'))
        self.assertEqual([(x['quantity'],x['role']) for x in self.fills(bidder,r['revision'])['items']],
                         [('0.02','maker'),('0.01','taker')])
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT SUM(quantity) FROM fills WHERE buy=?',(oid,)).fetchone(),(4000000,))

    def test_bounded_fill_pages_exclude_previous_and_future_trades_on_same_perpetual_order(self):
        buyer,uid=self.funded('editpage','futures'); seller,_=self.funded('editpagepeer','futures')
        k=dict(venue='perp',sym='SOL',leverage=5)
        oid=self.order(buyer,'buy','3',99,**k)['id']
        self.order(seller,'sell','.2',99,**k)
        self.order(seller,'sell','.3',100,**k); self.order(seller,'sell','.4',101,**k)
        amended=self.edit(buyer,self.current(buyer,oid),'2',101); revision=amended['revision']
        self.assertEqual((amended['id'],amended['filledBefore'],amended['filled'],amended['remaining']),(oid,'0.2','0.7','1.3'))
        page=self.fills(buyer,revision,limit=1)
        self.assertEqual((page['owner'],page['order'],page['items'][0]['price']),(uid,oid,'101'))
        self.assertEqual(page['items'][0]['seq'],page['next'])
        self.order(seller,'sell','.5',101,**k)
        self.f.stop(); self.f.start()
        self.assertEqual(self.fills(buyer,revision,limit=1),page)
        last=self.fills(buyer,revision,before=page['next'],limit=1)
        self.assertEqual((last['items'][0]['price'],last['items'][0]['amount'],last['next']),('100','30',None))
        with closing(sqlite3.connect(self.f.db)) as db:
            previous,future=db.execute('SELECT MIN(seq),MAX(seq) FROM fills WHERE buy=?',(oid,)).fetchone()
        for cursor in (previous,future):self.fills(buyer,revision,before=cursor,want=422)
        self.fills(seller,revision,want=422); self.fills('',revision,want=401)
        self.fills(buyer,revision,limit=0,want=422)
        noncrossing=self.edit(buyer,self.current(buyer,oid),'.5',98)
        self.assertNotIn('fillDetails',noncrossing)
        self.fills(buyer,noncrossing['revision'],want=422)

    def test_read_only_receipt_recovers_uncertain_delivery_and_checks_owner_and_payload(self):
        owner,uid=self.funded('editreceipt');other,_=self.funded('editreceiptpeer')
        oid=self.order(owner,'buy','.2',1999)['id'];r=self.current(owner,oid);nonce=uuid.uuid4().hex
        body=dict(kind='amend_order',id=oid,wallet='spot',venue='spot',symbol='ETH',price='1999',remaining='0.15',
                  expected=dict(revision=r['edit_revision'],price=r['price'],quantity=r['quantity'],remaining=r['remaining']))
        def get(t,body=body,want=200):return self.f.api('/orders/amendments/receipt',t,data=body,nonce=nonce,want=want)
        self.assertEqual(get(owner),dict(owner=uid,order=oid,item=None))
        result=self.f.api('/command',owner,data=body,nonce=nonce)
        self.assertEqual(get(owner)['item'],result)
        self.assertIsNone(get(other)['item'])
        get(owner,{**body,'price':'2001'},422);get(owner,{**body,'kind':'order'},422);get('',want=401)
        self.f.stop();self.f.start()
        self.assertEqual(get(owner)['item'],result)
        self.assertEqual(len(self.history(owner)['items']),1)
        self.assertEqual(self.wallet(owner,'spot','USDT','held'),Decimal('299.85'))

    def test_concurrent_review_fill_and_history_pagination(self):
        a,uid=self.funded('editrace');b,_=self.funded('editpeer')
        oid=self.order(a,'buy','.5',1996)['id'];old=self.current(a,oid)
        self.order(b,'sell','.05',1996);self.edit(a,old,'.4',1996,want=422)
        self.assertEqual(self.history(a)['items'],[])
        old=self.current(a,oid)
        def compete(q):
            try:return self.edit(a,old,q,1996)
            except AssertionError as exc:
                if 'got 422' not in str(exc):raise
                return None
        with ThreadPoolExecutor(max_workers=8) as pool:
            accepted=[r for r in pool.map(compete,[f'0.{40-i:02d}' for i in range(8)]) if r]
        self.assertEqual(len(accepted),1)
        nonce=uuid.uuid4().hex;review=self.current(a,oid)
        with ThreadPoolExecutor(max_workers=6) as pool:
            results=list(pool.map(lambda _:self.edit(a,review,'.32',1996,nonce=nonce),range(6)))
        self.assertTrue(all(r==results[0] for r in results))
        oldest=self.history(a,limit=1);self.assertEqual(oldest['owner'],uid)
        second=self.history(a,before=oldest['next'],limit=1);self.assertEqual(second['items'],accepted)
        self.assertIsNone(second['next'])
        self.assertEqual(len(self.history(a)['items']),2)
        self.f.api('/orders/amendments?limit=0',a,want=422)
        self.f.api('/orders/amendments',want=401)

class LegacyOrderPriority(PlatformCase):
    def test_old_open_orders_keep_their_identifiers_and_priority_across_migration(self):
        a,_,_=self.user('editlegacy1');b,_,_=self.user('editlegacy2');s,_,_=self.user('editlegacys')
        for token in (a,b):self.credit(token,1000);self.move(token,'spot',1000)
        self.credit(s,1,native=True);self.move(s,'spot',1,'ETH')
        first=self.order(a,'buy','.2',2000)['id'];second=self.order(b,'buy','.2',2000)['id']
        self.f.stop()
        try:
            with closing(sqlite3.connect(self.f.db)) as db,db:
                remove_account_stream_schema(db)
                remove_scaled_schema(db)
                db.execute('DROP TRIGGER account_amended')
                for idx in ('match_ask_priority','match_bid_priority'):db.execute('DROP INDEX '+idx)
                db.execute('DROP TABLE order_amendments')
                for col in ('amend_seq','amend_count','queue_anchor'):db.execute('ALTER TABLE orders DROP COLUMN '+col)
        finally:self.f.start()
        self.assertEqual(next(o['edit_revision'] for o in self.me(a)['orders'] if o['id']==first),'0')
        self.order(s,'sell','.22',2000)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT buy,quantity FROM fills WHERE buy IN (?,?) ORDER BY seq',(first,second)).fetchall(),
                             [(first,20000000),(second,2000000)])
            for side,cmp,direction in [('buy','>=','DESC'),('sell','<=','ASC')]:
                plan=[r[-1] for r in db.execute(f"EXPLAIN QUERY PLAN SELECT o.id FROM orders o JOIN users u ON u.id=o.uid WHERE venue=? AND symbol=? AND side=? AND state='open' AND uid<>? AND u.frozen=0 AND u.banned=0 AND price {cmp} ? AND price BETWEEN ? AND ? ORDER BY price {direction},COALESCE(queue_anchor,seq),iceberg_turn,amend_seq LIMIT 1",('spot','ETH',side,'nobody',2000*10**8,1,3000*10**8))]
                self.assertTrue(any('match_' in x and '_priority' in x for x in plan),plan)
                self.assertFalse(any('TEMP B-TREE' in x for x in plan),plan)
