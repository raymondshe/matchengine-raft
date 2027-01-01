"""C2C collateral, two-person settlement and concurrent reservation through the HTTP API."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import sqlite3
from uuid import uuid4
from test_platform import PlatformCase


class MerchantFlows(PlatformCase):
    def merchant(self, name, total, bond):
        merchant, uid, _ = self.user(name)
        self.credit(merchant, total)
        self.f.cmd(merchant, 'merchant_apply')
        self.f.cmd(self.admin, 'merchant_review', target=uid, decision='approved',
                   required=str(bond), reason='测试核定额度')
        self.f.cmd(merchant, 'merchant_pledge', quantity=str(bond))
        return merchant, uid

    def post(self, merchant, quantity='100', maximum='100', **options):
        fields = dict(side='sell', price='7', quantity=quantity, minimum='1',
                      maximum=maximum, method='转账', payment='隔离联调凭据')
        return self.f.cmd(merchant,'ad',**{**fields,**options})

    def test_guest_shop_uses_exact_merchant_and_live_collateral_in_both_directions(self):
        from urllib.parse import urlencode
        import json
        a,aid=self.merchant('same-shop-name',300,75)
        b,bid=self.merchant('same-shop-name',200,40)
        buyer,_,_=self.user('shop-checkout')
        venue=dict(methods=['wechat'],payAccounts={'wechat':'private-shop-account'})
        sell=self.post(a,'35','20',**venue)['id']
        second=self.post(a,'30','20',price='7.01',**venue)['id']
        buy=self.post(a,'15','10',side='buy',methods=['bank'])['id']
        other=self.post(b,'20','15',price='6.95',**venue)['id']
        def page(owner,side='buy',want=200,**extra):
            return self.f.api('/c2c/market?'+urlencode(dict(owner=owner,side=side,limit=1,**extra)),want=want)
        first=page(aid)
        self.assertEqual(first['shop'],dict(id=aid,nick='same-shop-name',bondAsset='USDT',bondPosted='75',
            completed30d=0,closed30d=0,sellAds=2,buyAds=1,feedbackScore=dict(positive=0,negative=0)))
        self.assertEqual([v['id'] for v in first['items']],[sell])
        self.assertEqual(page(aid,cursor=first['next'])['items'][0]['id'],second)
        self.assertEqual(page(aid,'sell')['items'][0]['id'],buy)
        self.assertEqual(page(bid)['items'][0]['id'],other)
        self.assertEqual((page(bid,'sell')['items'],page(bid,'sell')['shop']['bondPosted']),([],'40'))
        page(bid,cursor=first['next'],want=422)
        self.assertFalse(any(s in json.dumps(first) for s in ('private-shop-account','@customer.test','payAccounts')))
        oid=self.f.cmd(buyer,'p2p_order',ad=sell,channel='wechat',expectedPrice='7',quantity='5')['id']
        self.f.cmd(buyer,'p2p_step',id=oid,step='cancel')
        self.assertEqual((page(aid)['shop']['closed30d'],page(bid)['shop']['closed30d']),(1,0))
        self.f.cmd(self.admin,'user_control',target=aid,field='frozen',value=True,reason='商家担保复核')
        self.assertEqual((page(aid)['shop'],page(aid)['items']),(None,[]))
        self.assertEqual(page(bid)['shop']['id'],bid)
        self.assertIsNone(page('unknown-public-id')['shop'])
        page('invalid id',want=422)

    def test_public_methods_never_disclose_legacy_payment_text(self):
        m,mid=self.merchant('legacy-hall-privacy',100,25)
        buyer=self.user('legacy-hall-buyer')[0]
        for description,public,channel in [('银行卡 private-note-0917','银行卡','bank'),('private-note-0917','转账','')]:
            ad=self.post(m,'10','10',method=description,payment='private-instructions-971')['id']
            for page in (self.f.api('/c2c/market?merchant=legacy-hall-privacy')['items'],self.f.api('/ads')):
                item=next(row for row in page if row['id']==ad)
                self.assertEqual((item['method'],item['bond_posted']),(public,'25'))
                self.assertNotIn('private-',str(item))
            oid=self.f.cmd(buyer,'p2p_order',ad=ad,quantity='2',**({'channel':channel} if channel else {}))['id']
            own=next(row for row in self.f.api('/c2c/orders?state=open',buyer)['items'] if row['id']==oid)
            self.assertEqual(own['payinfo'],'private-instructions-971')
            self.f.cmd(buyer,'p2p_step',id=oid,step='cancel')
            self.f.cmd(m,'unlist',id=ad)
        self.assertEqual(self.wallet(m,'merchant_bond',field='held'),25)

    def test_guest_filtered_market_checkout_private_chat_and_history(self):
        from urllib.parse import urlencode
        import json
        m,mid=self.merchant('hall-private-merchant',500,50)
        b,bid,_=self.user('hall-buyer');other=self.user('hall-other')[0]
        terms=dict(methods=['bank','wechat'],payAccounts={'bank':'private-bank-test','wechat':'private-wechat-test'},minimum='10')
        first=self.post(m,'50','20',price='7',**terms)['id']
        second=self.post(m,'50','20',price='7.10',**terms)['id']
        def page(**extra):
            return self.f.api('/c2c/market?'+urlencode(dict(side='buy',channel='wechat',unit='CNY',amount='75',merchant='hall-private',limit=1,**extra)))
        start=page();self.assertEqual(start['items'][0]['id'],first)
        self.assertEqual(start['items'][0]['bond_posted'],'50')
        self.assertEqual(page(minBond='50')['items'][0]['id'],first)
        self.assertEqual(page(minBond='50.000001')['items'],[])
        self.assertEqual(page(minBond='0',cursor=start['next'])['items'][0]['id'],second)
        bonded=page(minBond='50')
        self.assertEqual(page(minBond='50',cursor=bonded['next'])['items'][0]['id'],second)
        self.f.api('/c2c/market?'+urlencode(dict(side='buy',channel='wechat',unit='CNY',amount='75',merchant='hall-private',limit=1,minBond='1',cursor=start['next'])),want=422)
        self.f.api('/c2c/market?minBond=0.0000001',want=422)
        self.assertFalse(any(x in json.dumps(start) for x in ['private-bank-test','private-wechat-test','@customer.test']))
        self.assertEqual(page(cursor=start['next'])['items'][0]['id'],second)
        late=self.post(m,'50','20',price='7.05',**terms)['id']
        self.assertEqual(page(cursor=start['next'])['items'][0]['id'],second)
        self.assertEqual(self.f.api('/c2c/market?merchant=hall-private&unit=USDT&amount=25')['items'],[])
        self.assertEqual(self.f.api('/c2c/market?merchant=hall-private&channel=alipay')['items'],[])
        self.f.api('/c2c/market?side=sell&cursor='+start['next'],want=422)
        self.f.cmd(b,'p2p_order',ad=first,quantity='10',expectedPrice='7.02',channel='bank',want=422)
        self.f.cmd(b,'p2p_order',ad=first,quantity='10',want=422)
        oid=self.f.cmd(b,'p2p_order',ad=first,quantity='10',expectedPrice='7',channel='wechat')['id']
        url='/c2c/messages?order='+oid
        orders=self.f.api('/c2c/orders?state=open',b)['items']
        self.assertEqual(orders[0]['payinfo'],'private-wechat-test')
        self.assertEqual(self.f.api('/c2c/orders',other)['items'],[])
        self.f.api(url,other,want=422)
        self.f.cmd(other,'p2p_message',order=oid,body='private',want=422)
        n=uuid4().hex
        for _ in range(2): self.f.cmd(b,'p2p_message',order=oid,body='已核对本单收款通道',nonce=n)
        self.f.cmd(m,'p2p_message',order=oid,body='好的，请按订单金额转账')
        latest=self.f.api(url+'&limit=1',b)
        self.assertFalse(latest['items'][0]['mine'])
        previous=self.f.api(url+'&before='+latest['next']+'&limit=1',b)
        self.assertTrue(previous['items'][0]['mine']);self.assertIsNone(previous['next'])
        self.f.cmd(b,'p2p_step',id=oid,step='paid')
        self.f.release(m,oid)
        self.assertEqual(self.wallet(b),10)
        self.assertEqual(self.wallet(m,'merchant_bond',field='held'),50)
        self.assertEqual(self.f.api('/c2c/orders?state=closed',b)['items'][0]['payinfo'],'')
        self.assertEqual(self.f.api('/c2c/orders?state=open',b)['items'],[])
        self.assertFalse(self.f.api(url,b)['writable'])
        self.f.cmd(b,'p2p_message',order=oid,body='已结束',want=422)
        self.assertEqual(page()['items'][0]['completed30d'],1)
        for ad in [first,second,late]: self.f.cmd(m,'unlist',id=ad)

    def test_bond_separate_and_legacy_admission(self):
        m,uid,_=self.user('legacy_bond')
        self.f.cmd(m,'merchant_apply')
        self.f.cmd(self.admin,'merchant_review',target=uid,decision='approved',reason='旧版申请')
        self.post(m,want=422)
        self.f.cmd(self.admin,'merchant_review',target=uid,decision='approved',
                   required='50',reason='对旧商家补核金额')
        self.f.cmd(m,'merchant_pledge',quantity='50',want=422)
        self.credit(m,150)
        self.f.cmd(m,'merchant_pledge',quantity='49',want=422)
        nonce=uuid4().hex
        with ThreadPoolExecutor(max_workers=5) as pool:
            refs=list(pool.map(lambda _:self.f.cmd(m,'merchant_pledge',quantity='50',nonce=nonce)['reference'],range(5)))
        self.assertEqual(len(set(refs)),1)
        self.assertEqual(self.wallet(m),100)
        self.assertEqual(self.wallet(m,'merchant_bond',field='held'),50)
        self.f.cmd(m,'transfer',**{'from':'merchant_bond','to':'funding','asset':'USDT','quantity':'1'},want=422)
        ad=self.post(m)['id']
        self.assertEqual(self.wallet(m,field='held'),100)
        self.assertEqual(next(r['bond_posted'] for r in self.f.api('/ads') if r['id']==ad),'50')
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=True,reason='检查锁定')
        self.assertEqual(self.wallet(m,'merchant_bond',field='held'),50)
        self.f.cmd(m,'merchant_exit',want=403)
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=False,reason='恢复')
        self.assertEqual(self.f.cmd(m,'merchant_exit')['returned'],'50')
        self.assertEqual(self.wallet(m),150)
        self.assertEqual(self.me(m)['user']['merchant'],'none')

    def test_concurrent_orders_single_escrow(self):
        m,_=self.merchant('race_merchant',100,40)
        ad=self.post(m,'60','60')['id']
        buyers=[self.user('racebuyer')[0] for _ in range(3)]
        with ThreadPoolExecutor(max_workers=9) as pool:
            outcomes=list(pool.map(lambda i:(i,self.f.cmd(buyers[i%3],'p2p_order',ad=ad,quantity='30',want=(200,422))),range(9)))
        filled=[(buyers[i%3],r['id']) for i,r in outcomes if 'id' in r]
        self.assertEqual(len(filled),2)
        self.f.cmd(m,'merchant_exit',want=422)
        self.f.cmd(m,'unlist',id=ad)
        for b,oid in filled:
            self.f.cmd(b,'p2p_step',id=oid,step='cancel')
        self.assertEqual(self.wallet(m),60)
        self.assertEqual(self.wallet(m,field='held'),0)
        self.f.cmd(m,'merchant_exit')
        self.assertEqual(self.wallet(m),100)

    def test_dispute_payout_quorum_and_replay(self):
        m,mid=self.merchant('claimmerchant',130,50)
        buyer,bid,_=self.user('claimbuyer')
        ad=self.post(m,'80','80')['id']
        oid=self.f.cmd(buyer,'p2p_order',ad=ad,quantity='40')['id']
        self.f.cmd(buyer,'p2p_step',id=oid,step='paid')
        thread=self.f.cmd(buyer,'p2p_step',id=oid,step='dispute',reason='隔离测试，核验凭证')['ticket']
        own=self.f.cmd(m,'p2p_step',id=oid,step='appeal_chat')['ticket']
        self.assertNotEqual(thread,own)
        self.assertEqual(self.f.cmd(m,'p2p_step',id=oid,step='appeal_chat')['ticket'],own)
        self.f.api('/tickets/'+thread+'/messages',m,want=422)
        fields=dict(order=oid,quantity='15',reason='测试核验意见',disposition='resolve_release')
        self.f.cmd(buyer,'bond_propose',**fields,want=403)
        self.f.cmd(self.support,'bond_propose',**fields,want=422)
        self.f.cmd(self.support,'claim_ticket',id=thread)
        self.f.cmd(self.support,'bond_propose',**{**fields,'quantity':'41'},want=422)
        # An administrator who proposes a payout cannot approve it themselves.
        self.f.cmd(self.admin,'claim_ticket',id=own)
        self.f.cmd(self.admin,'bond_propose',**fields,want=422)
        supervisor,reviewer_id,_=self.user('second_reviewer')
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("UPDATE users SET role='admin' WHERE id=?",(reviewer_id,))
        first=self.f.cmd(self.admin,'bond_propose',**fields)['id']
        self.f.cmd(self.admin,'bond_review',id=first,decision='approved',reason='同人不得复核',want=422)
        self.f.cmd(self.support,'bond_review',id=first,decision='approved',reason='坐席无财务复核权',want=403)
        # A second independent administrator can return the proposal in this isolated deployment.
        self.f.cmd(supervisor,'bond_review',id=first,decision='rejected',reason='补充材料')
        attempt=self.f.cmd(self.support,'bond_propose',**fields)['id']
        self.f.cmd(self.admin,'bond_withdraw',id=attempt,reason='他人的方案',want=422)
        self.f.cmd(self.support,'bond_withdraw',id=attempt,reason='修改核验依据')
        self.assertEqual(self.f.api('/tickets/'+thread+'/messages',self.support)['dispute']['claim_state'],'withdrawn')
        self.f.cmd(self.support,'unclaim_ticket',id=thread)
        self.f.cmd(self.support,'bond_propose',**fields,want=422)
        self.f.cmd(self.support,'claim_ticket',id=thread)
        claim=self.f.cmd(self.support,'bond_propose',**fields)['id']
        self.f.cmd(self.admin,'p2p_step',id=oid,step='resolve_refund',reason='不能跳过待复核款项',want=422)
        self.assertEqual(self.me(m)['bond']['reserved'],'15')
        self.assertNotIn(ad,[r['id'] for r in self.f.api('/ads')])
        self.f.cmd(buyer,'p2p_order',ad=ad,quantity='1',want=422)
        self.f.cmd(m,'merchant_exit',want=422)
        self.f.cmd(self.support,'bond_propose',**fields,want=422)
        nonce=uuid4().hex
        with ThreadPoolExecutor(max_workers=4) as pool:
            states=list(pool.map(lambda _:self.f.cmd(self.admin,'bond_review',id=claim,decision='approved',reason='独立复核',nonce=nonce)['state'],range(4)))
        self.assertEqual(states,['approved']*4)
        self.assertEqual(self.wallet(buyer),55)
        self.assertEqual(self.wallet(m,'merchant_bond',field='held'),35)
        self.assertEqual(self.wallet(m,field='held'),40)
        self.assertEqual(self.me(m)['bond']['shortfall'],'15')
        self.f.cmd(self.admin,'bond_review',id=claim,decision='approved',reason='重复',want=422)
        case=self.f.api('/tickets/'+thread+'/messages',buyer)
        self.assertEqual(case['dispute']['claim_state'],'approved')
        self.assertTrue(any('赔付已复核' in msg['body'] for msg in case['messages']))
        self.assertEqual(self.f.api('/staff/claims',self.admin)[0]['beneficiary'],bid)
        self.assertEqual(self.f.api('/staff/claims',self.admin)[0]['merchant'],mid)
        self.f.cmd(m,'merchant_exit')
        self.assertEqual(self.wallet(m)+self.wallet(buyer),130)


class FiatProviderFlows(PlatformCase):
    sandbox = True

    def setUp(self):
        self.m,self.mid,_=self.user('sandbox_shop')
        self.b,_,_=self.user('sandbox_buyer')
        for uid in (self.m,self.b):
            self.f.cmd(uid,'sandbox_fund')
        self.f.cmd(self.m,'merchant_apply')
        self.f.cmd(self.admin,'merchant_review',target=self.mid,decision='approved',required='100',reason='隔离额度')
        self.f.cmd(self.m,'merchant_pledge',quantity='100')

    def post(self,side,methods):
        return self.f.cmd(self.m,'ad',side=side,price='7.15',minimum='1',maximum='60',
                          quantity='150',methods=methods)['id']

    def test_three_providers_and_receipts(self):
        ad=self.post('sell',['alipay','wechat','bank'])
        listing=next(r for r in self.f.api('/ads') if r['id']==ad)
        self.assertEqual(set(listing['methods']),{'alipay','wechat','bank'})
        self.f.cmd(self.b,'p2p_order',ad=ad,channel='other',quantity='10',want=422)
        for channel in ('alipay','wechat','bank'):
            oid=self.f.cmd(self.b,'p2p_order',ad=ad,channel=channel,quantity='10')['id']
            self.f.cmd(self.b,'p2p_step',id=oid,step='paid',want=422)
            self.f.cmd(self.m,'sandbox_pay',id=oid,want=422)
            with ThreadPoolExecutor(max_workers=4) as pool:
                refs=list(pool.map(lambda _:self.f.cmd(self.b,'sandbox_pay',id=oid)['reference'],range(4)))
            self.assertEqual(len(set(refs)),1)
            self.f.release(self.m,oid)
            r=next(o for o in self.me(self.m)['p2p'] if o['id']==oid)
            self.assertEqual((r['state'],r['channel'],r['payment_reference']),('filled',channel,refs[0]))
            self.assertEqual(self.me(self.b)['sandbox']['accounts'][channel],'2928.50')
            self.assertEqual(self.me(self.m)['sandbox']['accounts'][channel],'3071.50')
        self.assertEqual(self.wallet(self.b),1030)
        self.f.cmd(self.m,'merchant_exit')
        self.assertEqual(self.wallet(self.m),970)
        self.assertEqual(self.f.api('/health')['mode'],'c2c-sandbox')
        self.f.cmd(self.b,'sandbox_fund')
        self.assertEqual(self.wallet(self.b),1030)

    def test_fiat_refund_and_reconciliation(self):
        ad=self.post('buy',['bank'])
        self.f.cmd(self.b,'p2p_order',ad=ad,quantity='20',channel='wechat',want=422)
        oid=self.f.cmd(self.b,'p2p_order',ad=ad,quantity='20',channel='bank')['id']
        self.assertEqual(self.wallet(self.b,field='held'),20)
        self.f.cmd(self.m,'sandbox_pay',id=oid)
        self.f.cmd(self.m,'p2p_step',id=oid,step='dispute',reason='核对收款方退款')
        self.f.cmd(self.admin,'p2p_step',id=oid,step='resolve_refund',reason='通过通道退回')
        self.assertEqual(self.wallet(self.b),1000)
        self.assertEqual(self.wallet(self.b,field='held'),0)
        before=self.me(self.b)
        r=next(o for o in before['p2p'] if o['id']==oid)
        self.assertTrue(r['refund_ref'] and r['payment_reference'] and r['refund_time'])
        for token in (self.m,self.b):
            self.assertEqual(self.me(token)['sandbox']['accounts']['bank'],'3000.00')
        self.assertTrue(self.f.cmd(self.m,'sandbox_pay',id=oid)['refunded'])
        unpaid=self.f.cmd(self.b,'p2p_order',ad=ad,quantity='2',channel='bank')['id']
        self.f.cmd(self.b,'p2p_step',id=unpaid,step='dispute',reason='尚未支付')
        self.f.cmd(self.admin,'p2p_step',id=unpaid,step='resolve_release',reason='缺少回执',want=422)
        self.f.cmd(self.admin,'p2p_step',id=unpaid,step='resolve_refund',reason='未支付')

    def test_database_modes_and_mainnet_isolation(self):
        import subprocess
        from fixture import BIN
        self.assertEqual(self.me(self.b)['networks'],{network:False for network in ('ERC20','TRC20','BTC','BSC','SOL')})
        for network in ('ERC20','TRC20'):
            self.f.cmd(self.b,'address',network=network,want=422)
            self.f.api('/deposits/verify',self.b,{'network':network,'txid':'1'*64},want=422)
        p=subprocess.run([str(BIN),'init-staff'],env={**self.f.env,'EXCHANGE_DB':str(self.f.db)},capture_output=True,timeout=5)
        self.assertNotEqual(p.returncode,0)
        self.assertIn('联调库',p.stderr.decode())
        business=self.f.path/'business.sqlite3'
        with closing(sqlite3.connect(business)) as db, db:
            db.execute('CREATE TABLE existing_business(id INTEGER)')
        p=subprocess.run([str(BIN),'serve-c2c-sandbox'],env={**self.f.env,'EXCHANGE_SANDBOX_DB':str(business)},capture_output=True,timeout=5)
        self.assertNotEqual(p.returncode,0)
        self.assertIn('单独',p.stderr.decode())
        with closing(sqlite3.connect(business)) as db:
            self.assertEqual(db.execute('SELECT name FROM sqlite_schema').fetchall(),[('existing_business',)])
