"""Perpetual BBO admission and conditional exits on an isolated, funded book."""
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal
from urllib.parse import urlencode

from test_platform import PlatformCase


class PerpetualPriceMatch(PlatformCase):
    sandbox = True

    def setUp(self):
        self.tokens = []

    def actor(self, label):
        token, uid, _ = self.user(label)
        self.tokens.append(token)
        self.f.cmd(token, 'sandbox_fund')
        self.move(token, 'futures', 900)
        return token, uid

    def tearDown(self):
        for token in self.tokens:
            for o in self.me(token)['orders']:
                if o['state'] == 'open':
                    self.f.cmd(token, 'cancel_order', id=o['id'])
        self.f.prices['SOL'] = 100
        self.wait_for(lambda: self.f.api('/market?venue=perp&symbol=SOL')['mark']['price'] == '100')
        self.f.cli('audit-price-matches')
        super().tearDown()

    def fixed(self, t, side, price, q='.1', **terms):
        return self.order(t, side, q, price, venue='perp', sym='SOL', leverage=5, **terms)

    def bbo(self, t, mode, side='buy', quantity='.1', **kw):
        return self.f.cmd(t, 'order', **{**dict(venue='perp', symbol='SOL', type='limit', side=side,
                          leverage=5, quantity=quantity, priceMatch=mode), **kw})

    def quote(self, mode, side='buy', want=200):
        return self.f.api('/market/price-match?'+urlencode(dict(symbol='SOL', side=side, priceMatch=mode)), want=want)

    def receipt(self, t, oid, suffix='', want=200):
        return self.f.api('/orders/receipt?order='+oid+suffix, t, want=want)

    def test_native_side_distinct_levels_and_restrictions(self):
        a,_=self.actor('bbo-depth')
        crossed,uid=self.actor('bbo-restrict')
        bids=[str(Decimal('99')-Decimal(i)/100) for i in range(20)]
        asks=[str(Decimal('101')+Decimal(i)/100) for i in range(20)]
        for bid,ask in zip(bids,asks):
            self.fixed(a,'buy',bid)
            self.fixed(a,'sell',ask)
        self.fixed(a,'buy',bids[0])
        self.fixed(crossed,'sell','100.5')
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=True,reason='测试冻结账户盘口')
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=False,reason='结束测试核对')
        modes=self.f.api('/market?venue=perp&symbol=SOL')['rules']['priceMatchModes']
        self.assertEqual(len(modes),8)
        self.assertNotIn('priceMatchModes',self.f.api('/market?venue=spot&symbol=SOL')['rules'])
        for side in ('buy','sell'):
            for mode in modes:
                q=self.quote(mode,side)
                rank=int(mode.partition('_')[2] or 1)
                book_side=side if mode.startswith('QUEUE') else ('sell' if side=='buy' else 'buy')
                ladder=asks if book_side=='sell' else bids
                self.assertEqual((q['side'],q['bookSide'],q['level'],q['levels'],q['price']),
                                 (side,book_side,rank,ladder[:rank],ladder[rank-1]))
        self.quote('OPPONENT_2',want=422)
        self.quote('QUEUE','invalid',422)
        for terms in ({'price':'99'},{'price':None},{'chartPrice':{}},{'venue':'spot'},{'type':'market'}):
            self.bbo(a,'QUEUE',want=422,**terms)
        self.bbo(a,None,want=422)
        self.bbo(a,'QUEUE',quantity='100000',want=422)

    def test_preview_changes_before_commit_fills_and_idempotent_recovery(self):
        a,uid=self.actor('bbo-take')
        s,_=self.actor('bbo-sell')
        asks=[self.fixed(s,'sell',p)['id'] for p in (100,101,102,103,104)]
        preview=self.quote('OPPONENT_5')
        self.assertEqual(preview['price'],'104')
        self.f.cmd(s,'cancel_order',id=asks[0])
        self.bbo(a,'OPPONENT_5',want=422)
        self.fixed(s,'sell',105)
        nonce=uuid.uuid4().hex
        def submit(_):
            return self.bbo(a,'OPPONENT_5',quantity='.6',nonce=nonce)
        with ThreadPoolExecutor(6) as pool:
            receipts=list(pool.map(submit,range(6)))
        r=receipts[0]
        self.assertTrue(all(x==r for x in receipts))
        q=r['pricing']
        self.assertGreater(int(q['bookRevision']),int(preview['bookRevision']))
        self.assertEqual((q['price'],r['filled'],r['remaining'],r['state']),('105','0.5','0.1','open'))
        self.fixed(s,'sell',106)
        oid=r['id']
        d=self.receipt(a,oid)
        self.assertEqual(d['detail']['pricing'],q)
        self.assertEqual((d['detail']['price'],d['detail']['reserve']),('105','2.1'))
        self.assertEqual([(f['price'],f['quantity'],f['role']) for f in d['items']],
                         [(str(n),'0.1','taker') for n in range(105,100,-1)])
        self.assertEqual(sum(Decimal(f['amount']) for f in d['items']),Decimal('51.5'))
        self.assertEqual(d['executionSummary'],dict(count='5',quantity='0.5',averagePrice='103',quoteAmount='51.5',quoteAsset='USDT'))
        raw=next(o for o in self.me(a)['orders'] if o['id']==oid)
        self.assertEqual((raw['price_match'],raw['price']),('OPPONENT_5','105'))
        receipt=self.f.api('/orders/receipt',a,dict(kind='order',venue='perp',symbol='SOL',type='limit',
            side='buy',leverage=5,quantity='.6',priceMatch='OPPONENT_5'),nonce)
        self.assertEqual((receipt['owner'],receipt['item']),(uid,r))
        self.receipt(s,oid,'&pricingRevision=0',422)
        self.assertEqual(self.receipt(a,oid,'&pricingRevision=0')['pricing'],q)
        staff=next(o for o in self.f.api('/staff/orders',self.admin) if o['id']==oid)
        self.assertEqual(staff['pricing'],q)
        case=self.f.cmd(a,'ticket',receipt={'type':'order','id':oid},body='核对盘口取价')
        self.assertEqual(self.f.api('/tickets/'+case['id']+'/messages',a)['caseReceipt']['current']['priceMatch'],'OPPONENT_5')

    def test_amend_requeues_and_retains_each_snapshot_and_manual_revision(self):
        t,_=self.actor('bbo-amend')
        book,_=self.actor('bbo-q')
        oid=self.fixed(book,'buy',95)['id']
        gtd=(int(time.time())+1200)*1000
        original=self.bbo(t,'QUEUE',timeInForce='GTD',goodTillDate=gtd)
        order=original['id']
        def amend(**fields):
            detail=self.receipt(t,order)['detail']
            return self.f.cmd(t,'amend_order',id=order,remaining='.1',venue='perp',symbol='SOL',wallet='futures',
                              expected={k:detail[k] for k in ('revision','price','remaining','quantity')},**fields)
        self.fixed(book,'buy',96)
        changed=amend(priceMatch='QUEUE')
        rev=changed['revision']
        self.assertEqual((changed['price'],changed['goodTillDate'],changed['reserveAfter']),('96',gtd,'1.92'))
        self.assertEqual(changed['pricing'],self.receipt(t,order,'&pricingRevision='+rev)['pricing'])
        self.assertEqual(self.f.api('/orders/amendments?order='+order,t)['items'][0],changed)
        same=amend(priceMatch='QUEUE')
        self.assertNotEqual(same['revision'],rev)
        amend(priceMatch='QUEUE_20',want=422)
        fixed=amend(price='94')
        self.assertNotIn('pricing',fixed)
        d=self.receipt(t,order)['detail']
        self.assertEqual(d['initialPricing'],original['pricing'])
        self.assertNotIn('priceMatch',d)
        self.receipt(t,order,'&pricingRevision='+fixed['revision'],422)
        self.assertEqual(self.receipt(t,order,'&pricingRevision=0')['pricing'],original['pricing'])
        self.f.cmd(book,'cancel_order',id=oid)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.receipt(t,order,'&pricingRevision='+rev)['pricing'],changed['pricing'])

    def test_trigger_reads_fresh_book_and_missing_depth_leaves_the_position(self):
        buyer,_=self.actor('bbo-long')
        seller,_=self.actor('bbo-short')
        book,_=self.actor('bbo-trigger-book')
        self.fixed(buyer,'buy',100,'1')
        self.fixed(seller,'sell',100,'1')
        cid=self.me(buyer)['contracts'][0]['id']
        terms=dict(symbol='SOL',contract=cid,workingType='mark',sizeMode='fixed',quantity='.3')
        take=dict(trigger='102',execution='limit',priceMatch='OPPONENT',timeInForce='IOC')
        stop=dict(trigger='102',execution='limit',priceMatch='OPPONENT_5')
        self.f.cmd(buyer,'position_exit',takeProfit=take,**terms)
        self.f.cmd(seller,'position_exit',stopLoss=stop,**terms)
        self.fixed(book,'buy',101,'.2')
        self.f.prices['SOL']=102
        def plan(t):
            return self.f.api('/positions/exits',t)['items'][0]
        self.wait_for(lambda:plan(buyer)['state']=='triggered' and plan(seller)['state']=='expired')
        long,short=plan(buyer),plan(seller)
        self.assertEqual((long['leg'],long['takeProfit']['priceMatch'],long['takeProfit']['price'],long['order']['initialPricing']['price']),
                         ('takeProfit','OPPONENT',None,'101'))
        self.assertEqual((long['order']['state'],long['order']['filled'],long['order']['remaining']),('expired','0.2','0.1'))
        self.assertEqual((short['leg'],short['order']),('stopLoss',None))
        self.assertIn('第 5 档',short['reason'])
        for t in (buyer,seller):
            lot=self.f.api('/positions/risk?symbol=SOLUSDT&selected='+cid,t)['selected']
            self.assertEqual((lot['quantity'],lot['closeable']),('0.8','0.8'))
        self.f.cmd(buyer,'position_exit',takeProfit={**take,'price':'101'},expectedLatest=long['id'],**terms,want=422)

    def test_post_only_fok_and_own_quotes_rollback_cleanly(self):
        t,_=self.actor('bbo-tif')
        peer,_=self.actor('bbo-size')
        self.fixed(peer,'sell',101)
        self.bbo(t,'OPPONENT',timeInForce='GTX',want=422)
        r=self.bbo(t,'OPPONENT',quantity='.2',timeInForce='FOK')
        self.assertEqual((r['state'],r['filled'],self.wallet(t,'futures','USDT','held')),('expired','0',0))
        self.assertEqual(self.receipt(t,r['id'])['items'],[])
        self.assertIsNone(self.receipt(t,r['id'])['executionSummary']['averagePrice'])
        self.fixed(t,'sell',100)
        r=self.bbo(t,'OPPONENT',selfTradePreventionMode='EXPIRE_TAKER')
        self.assertEqual((r['filled'],r['preventedQuantity'],r['pricing']['price']),('0','0.1','100'))
        self.assertEqual(self.receipt(t,r['id'])['items'],[])
        self.f.api('/staff/orders',self.support,want=403)

    def test_weighted_summary_includes_all_pages_then_extends_after_a_maker_fill(self):
        t,_=self.actor('fill-average')
        peer,_=self.actor('fill-average-book')
        self.fixed(peer,'sell',100,'.2')
        self.fixed(peer,'sell',101,'.4')
        order=self.fixed(t,'buy',102,'.8')['id']
        first=self.receipt(t,order,'&limit=1')
        expected=dict(count='2',averagePrice='100.66666667',quantity='0.6',quoteAmount='60.4',quoteAsset='USDT')
        self.assertEqual(first['executionSummary'],expected)
        self.assertEqual(self.receipt(t,order,'&before='+first['next'])['executionSummary'],expected)
        self.fixed(peer,'sell',100,'.2')
        actual=dict(count='3',averagePrice='101',quantity='0.8',quoteAmount='80.8',quoteAsset='USDT')
        self.assertEqual(self.receipt(t,order,'&fill='+first['items'][0]['seq'])['executionSummary'],actual)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.receipt(t,order)['executionSummary'],actual)

    def test_bbo_is_still_checked_against_the_current_mark_before_funds_move(self):
        buyer,_=self.actor('bbo-band')
        seller,_=self.actor('bbo-band-sell')
        self.fixed(seller,'sell',109)
        self.assertEqual(self.quote('OPPONENT')['price'],'109')
        self.f.prices['SOL']=95
        self.wait_for(lambda:self.f.api('/market?venue=perp&symbol=SOL')['mark']['price']=='95')
        denied=self.bbo(buyer,'OPPONENT',want=422)
        self.assertIn('标记价',denied['error'])
        self.assertEqual(self.me(buyer)['orders'],[])
        self.assertEqual((self.wallet(buyer,'futures'),self.wallet(buyer,'futures','USDT','held')),(900,0))
