"""Execute BNB fee elections, mixed-asset fills and isolated reimbursements through Rust."""
import sqlite3
import uuid
from contextlib import closing
from decimal import Decimal as D
from urllib.parse import urlencode

from fixture import Instance
from native_fixture import NativeFixture
from test_c2c_incoming import second_service
from test_platform import PlatformCase


class BnbFees(PlatformCase):
    legacy_lan = False
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance(legacy_lan=self.legacy_lan).__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.node = NativeFixture(self.f)
        self.addCleanup(self.node.close)
        self.admin = self.f.api('/login', data=self.f.staff['平台管理员'])['token']
        self.b, self.uid, _ = self.user('bnb-fee-buyer')
        self.s, self.sid, _ = self.user('bnb-fee-seller')
        self.credit(self.b, 1200)
        self.move(self.b, 'spot', 600)
        self.move(self.b, 'margin:ETH', 600)
        self.credit(self.s, 1, native=True)
        self.move(self.s, 'spot', 1, 'ETH')
        self.rates('ETH')
        self.wait_for(lambda: all((self.f.api('/market?venue=spot&symbol='+symbol)['mark'] or {}).get('fresh')
                                  for symbol in self.f.prices))

    def sql(self, query, args=()):
        with closing(sqlite3.connect(self.f.db)) as c, c:
            return c.execute(query, args).fetchall()

    def rates(self, symbol):
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol=symbol,makerPpm=500,takerPpm=1000,expected='0')

    def bnb(self, token, qty='1'):
        addr=self.node.assign(self,token,'BSC',self.me(token)['user']['id'])
        tx=self.node.create('BSC',addr,int(D(qty)*10**18),auto=False)
        self.assertEqual(D(self.f.verify(token,'BSC',tx)['amount']),D(qty))
        self.move(token,'spot',qty,'BNB')

    def setting(self, token, enabled=True):
        current=self.f.api('/fees/bnb',token)
        return self.f.cmd(token,'set_bnb_fee',enabled=enabled,expected=current['revision'])

    def detail(self, token, order):
        return self.f.api('/orders/receipt?order='+order,token)

    def delivery(self, token, want=200, **query):
        return self.f.api('/spot/settlements/receipt?'+urlencode(query),token,want=want)

    def audit(self):
        fees=self.f.api('/fees/audit',self.admin)
        self.assertEqual(fees['mismatches'],0,fees)
        self.f.cli('audit-wallets')
        self.f.cli('audit-spot-settlements')
        return fees['bnbDiscounts']

    def match(self, wallet='spot', **extra):
        seller=self.order(self.s,'sell','.1',2000)['id']
        buyer=self.order(self.b,'buy','.1',2000,wallet=wallet,**extra)['id']
        return buyer,seller

    def delay_rebate(self):
        self.sql("""CREATE TRIGGER hold_rebate BEFORE UPDATE OF state ON bnb_fee_fills WHEN OLD.state='pending'
                    BEGIN SELECT RAISE(ABORT,'isolated settlement interruption'); END""")

    def test_spot_both_sides_spend_bnb_and_link_only_the_owners_receipts(self):
        self.assertFalse(self.f.api('/fees/bnb',self.b)['enabled'])
        self.bnb(self.b); self.bnb(self.s)
        for who in (self.b,self.s): self.setting(who)
        buy,sell=self.match()
        for who,other,oid,native,standard,amount in [
            (self.b,self.s,buy,'ETH','0.0001','0.000375'),(self.s,self.b,sell,'USDT','0.1','0.0001875')]:
            report=self.detail(who,oid)
            f=report['items'][0]
            fee=f['commission']; proof=fee['bnbDiscount']
            self.assertEqual((fee['asset'],fee['paid'],fee['waived']),('BNB',amount,'0'))
            self.assertEqual((proof['standardAsset'],proof['standard'],proof['state']),(native,standard,'applied'))
            self.assertEqual(report['detail']['commission']['paidByAsset'],[{'asset':'BNB','amount':amount}])
            self.assertEqual(self.wallet(who,'spot','BNB'),1-D(amount))
            receipt=self.delivery(who,order=oid,fill=f['seq'])
            self.assertEqual(receipt['incoming']['fee'],'0')
            self.assertEqual(receipt['bnbMovements'][0]['freeDelta'],'-'+amount)
            seq=proof['paymentMovement']
            self.assertEqual(self.delivery(who,movement=seq),receipt)
            self.delivery(other,want=422,movement=seq)
            wallet=self.f.api('/wallets/history?wallet=spot&asset=BNB',who)['items']
            self.assertTrue(next(v for v in wallet if v['seq']==seq)['spotDelivery'])
            self.assertEqual(self.f.api('/fees/bnb',who)['items'][0]['order'],oid)
            events=self.f.api('/orders/executions?limit=5',who)['items']
            self.assertEqual(next(v for v in events if v['order']==oid)['commission'],fee)
        self.assertEqual(self.wallet(self.b,'spot','ETH'),D('.1'))
        self.assertEqual(self.wallet(self.s,'spot','USDT'),200)
        self.assertEqual(self.audit()['applied'],2)
        desk=self.f.api('/fees/entries?venue=spot&symbol=ETH',self.admin)['items']
        self.assertTrue(all(v['asset']=='BNB' and v['bnbDiscount']['state']=='applied' for v in desk))
        self.f.api('/fees/entries?venue=spot&symbol=ETH',self.s,want=403)

    def test_partial_order_obeys_the_fill_time_preference_and_reports_both_currencies(self):
        self.bnb(self.b)
        order=self.order(self.b,'buy','.2',2000)['id']
        nonce=uuid.uuid4().hex
        cmd=dict(enabled=True,expected='0',nonce=nonce)
        first=self.f.cmd(self.b,'set_bnb_fee',**cmd)
        self.assertEqual(self.f.cmd(self.b,'set_bnb_fee',**cmd),first)
        self.f.cmd(self.b,'set_bnb_fee',enabled=False,expected='0',want=422)
        self.order(self.s,'sell','.1',2000)
        self.setting(self.b,False)
        self.order(self.s,'sell','.1',2000)
        r=self.detail(self.b,order)
        self.assertEqual(r['detail']['commission']['paidByAsset'],[{'asset':'ETH','amount':'0.00005'},{'asset':'BNB','amount':'0.0001875'}])
        self.assertEqual(self.wallet(self.b,'spot','ETH'),D('.19995'))
        self.assertEqual({x['commission']['asset'] for x in r['items']},{'ETH','BNB'})
        self.assertEqual(self.audit()['applied'],1)
        self.assertFalse(self.me(self.b)['bnbFeePreference']['enabled'])

    def test_bnb_received_by_buy_can_pay_its_own_discount_without_double_counting(self):
        self.bnb(self.s)
        self.rates('BNB');self.setting(self.b)
        self.order(self.s,'sell','.4',400,sym='BNB')
        oid=self.order(self.b,'buy','.4',400,sym='BNB')['id']
        r=self.detail(self.b,oid);f=r['items'][0]
        self.assertEqual(self.wallet(self.b,'spot','BNB'),D('.3997'))
        self.assertEqual(r['detail']['commission']['paidByAsset'],[{'asset':'BNB','amount':'0.0003'}])
        receipt=self.delivery(self.b,order=oid,fill=f['seq'])
        self.assertEqual((receipt['incoming']['fee'],receipt['incoming']['net']),('0.0003','0.3997'))
        self.assertIn(receipt['bnbMovements'][0]['seq'],[m['seq'] for m in receipt['movements']])
        self.assertEqual(self.audit()['applied'],1)

    def test_original_fee_fallback_and_audit_detects_wrong_payment_or_wrong_sample(self):
        self.setting(self.b)
        oid,_=self.match();fee=self.detail(self.b,oid)['items'][0]['commission']
        self.assertEqual((fee['asset'],fee['paid'],fee['bnbDiscount']['reason']),('ETH','0.0001','balance'))
        self.assertEqual(self.audit()['standard'],1)
        self.bnb(self.b);oid,_=self.match()
        fee=self.detail(self.b,oid)['items'][0]['commission']
        self.sql('UPDATE bnb_fee_fills SET bnb_rate=bnb_rate+100 WHERE order_id=?',(oid,))
        self.assertGreater(self.f.api('/fees/audit',self.admin)['mismatches'],0)
        self.sql('UPDATE bnb_fee_fills SET bnb_rate=bnb_rate-100 WHERE order_id=?',(oid,))
        self.sql("UPDATE movements SET ref=ref||'x' WHERE seq=?",(fee['bnbDiscount']['paymentMovement'],))
        self.assertGreater(self.f.api('/fees/audit',self.admin)['mismatches'],0)
        self.delivery(self.b,want=422,movement=fee['bnbDiscount']['paymentMovement'])

    def test_margin_charges_standard_then_refunds_once_after_restart_with_two_workers(self):
        self.bnb(self.b);self.setting(self.b);self.delay_rebate()
        oid,_=self.match('margin')
        receipt=self.detail(self.b,oid);fill=receipt['items'][0]['seq']
        self.assertEqual(receipt['items'][0]['commission']['bnbDiscount']['state'],'pending')
        self.assertEqual(self.wallet(self.b,'margin:ETH','ETH'),D('.0999'))
        self.assertEqual(self.wallet(self.b,'spot','BNB'),1)
        self.assertEqual(self.audit()['pending'],1)
        self.setting(self.b,False)
        self.f.stop();self.sql('DROP TRIGGER hold_rebate');self.f.start()
        with second_service(self.f):
            self.wait_for(lambda:self.f.api('/fees/bnb',self.b)['items'][0]['discount']['state']=='applied')
        self.assertEqual(self.wallet(self.b,'margin:ETH','ETH'),D('.1'))
        self.assertEqual(self.wallet(self.b,'spot','BNB'),D('.999625'))
        delivery=self.delivery(self.b,order=oid,fill=fill)
        self.assertEqual(delivery['incoming']['fee'],'0.0001')
        moves=delivery['bnbMovements']
        self.assertEqual([(v['wallet'],v['freeDelta']) for v in moves],[('spot','-0.000375'),('margin:ETH','0.0001')])
        for leg in moves:self.assertEqual(self.delivery(self.b,movement=leg['seq']),delivery)
        self.assertEqual(self.detail(self.b,oid)['detail']['commission']['paidByAsset'],[{'asset':'BNB','amount':'0.000375'}])
        self.assertEqual(self.audit()['applied'],1)

    def test_statements_keep_the_fee_actually_paid_at_request_time_across_reimbursement(self):
        from statement_fixture import read_statement
        self.bnb(self.b); self.setting(self.b); self.delay_rebate()
        order,_=self.match('margin')
        day=self.f.api('/statements',self.b)['today']
        terms=dict(kind='trades',startDate=day,endDate=day,account='margin:ETH',asset='ETH')
        self.sql("CREATE TRIGGER pause_statement AFTER INSERT ON account_statements BEGIN UPDATE account_statements SET next_ms=next_ms+3600000 WHERE seq=NEW.seq; END")
        before=self.f.api('/statements',self.b,terms,uuid.uuid4().hex)['item']['id']
        self.sql('DROP TRIGGER hold_rebate')
        self.wait_for(lambda:self.f.api('/fees/bnb',self.b)['items'][0]['discount']['state']=='applied')
        self.sql('DROP TRIGGER pause_statement')
        after=self.f.api('/statements',self.b,terms,uuid.uuid4().hex)['item']['id']
        self.sql('UPDATE account_statements SET next_ms=0')
        self.wait_for(lambda:all(r['state']=='ready' for r in self.f.api('/statements',self.b)['items']))
        rows=[read_statement(self.f,self.b,report)[0] for report in (before,after)]
        self.assertEqual([r['委托编号'] for r in rows],[order,order])
        self.assertEqual([(r['实付手续费'],r['手续费资产'],r['手续费状态']) for r in rows],
                         [('0.0001','ETH','BNB 抵扣待结算'),('0.000375','BNB','BNB 已抵扣')])
        self.f.cli('audit-wallets')

    def test_margin_rechecks_spot_available_balance_before_any_reimbursement(self):
        self.bnb(self.b);self.setting(self.b);self.delay_rebate()
        oid,_=self.match('margin')
        self.move(self.b,'funding',1,'BNB',source='spot')
        self.sql('DROP TRIGGER hold_rebate')
        self.wait_for(lambda:self.f.api('/fees/bnb',self.b)['items'][0]['discount']['state']=='standard')
        fee=self.detail(self.b,oid)['items'][0]['commission']
        self.assertEqual((fee['paid'],fee['asset'],fee['bnbDiscount']['reason']),('0.0001','ETH','balance'))
        self.assertEqual(self.wallet(self.b,'margin:ETH','ETH'),D('.0999'))
        self.assertEqual(self.audit()['standard'],1)

    def test_failed_posting_rolls_back_both_assets_and_retries_original_trade(self):
        self.bnb(self.b);self.setting(self.b)
        seller=self.order(self.s,'sell','.1',2000)['id']
        self.sql("CREATE TRIGGER reject_fee BEFORE INSERT ON bnb_fee_fills BEGIN SELECT RAISE(ABORT,'temporary posting failure'); END")
        nonce=uuid.uuid4().hex
        body=dict(venue='spot',symbol='ETH',side='buy',type='limit',quantity='.1',price='2000')
        self.f.cmd(self.b,'order',nonce=nonce,want=500,**body)
        self.assertEqual(self.wallet(self.b,'spot','BNB'),1)
        self.assertEqual((self.wallet(self.b,'spot','ETH'),self.wallet(self.b,'spot','USDT')),(0,600))
        self.assertFalse(self.detail(self.s,seller)['items'])
        self.sql('DROP TRIGGER reject_fee')
        first=self.f.cmd(self.b,'order',nonce=nonce,**body)
        self.assertEqual(self.f.cmd(self.b,'order',nonce=nonce,**body),first)
        self.assertEqual(self.audit()['applied'],1)

    def test_market_by_quote_preserves_both_actual_fee_currencies_and_real_net_received(self):
        from test_quote_market import ticket, AUDIT
        self.bnb(self.b)
        self.move(self.b,'funding','.9995','BNB',source='spot')
        self.setting(self.b)
        self.order(self.s,'sell','.1',2000)
        self.order(self.s,'sell','.1',2000)
        nonce=uuid.uuid4().hex
        body=ticket(cash='400')
        result=self.f.cmd(self.b,'order',nonce=nonce,**body)
        q=result['quoteOrder']
        self.assertEqual(q['paidByAsset'],[{'asset':'ETH','amount':'0.0001'},{'asset':'BNB','amount':'0.000375'}])
        self.assertEqual((q['fee'],q['net'],q['baseFilled']),('0.0001','0.1999','0.2'))
        self.assertEqual(self.wallet(self.b,'spot','ETH'),D('.1999'))
        self.assertEqual(self.f.cmd(self.b,'order',nonce=nonce,**body)['quoteOrder'],q)
        self.assertEqual(self.detail(self.b,result['id'])['detail']['quoteOrder'],q)
        self.assertEqual(self.f.api(AUDIT,self.admin)['mismatches'],0)
        self.assertEqual((self.audit()['applied'],self.audit()['standard']),(1,1))

    def test_margin_repayment_uses_initial_net_and_refund_stays_in_the_same_pair(self):
        self.bnb(self.b);self.setting(self.b)
        self.credit(self.admin,1,native=True)
        self.f.cmd(self.admin,'fund_pool',asset='ETH',quantity='1')
        self.f.cmd(self.b,'borrow',symbol='ETH',asset='ETH',quantity='.2')
        prior=self.wallet(self.b,'margin:ETH','ETH')
        oid,_=self.match('margin',sideEffectType='AUTO_REPAY')
        self.wait_for(lambda:self.f.api('/fees/bnb',self.b)['items'][0]['discount']['state']=='applied')
        item=self.detail(self.b,oid)['items'][0]
        receipt=self.delivery(self.b,order=oid,fill=item['seq'])
        self.assertEqual((receipt['incoming']['net'],receipt['incoming']['repaid']),('0.0999','0.0999'))
        self.assertEqual(receipt['incoming']['afterRefundAvailable'],'0.0001')
        self.assertEqual(receipt['bnbMovements'][1]['freeDelta'],'0.0001')
        self.assertEqual(self.wallet(self.b,'margin:ETH','ETH')-prior,D('.0001'))
        self.assertEqual(self.audit()['applied'],1)

    def test_held_bnb_is_excluded_and_network_pause_falls_back_without_charging_spot(self):
        self.bnb(self.b);self.setting(self.b)
        held=self.order(self.b,'sell','1',400,sym='BNB')['id']
        oid,_=self.match()
        self.assertEqual(self.detail(self.b,oid)['items'][0]['commission']['bnbDiscount']['reason'],'balance')
        self.f.cmd(self.b,'cancel_order',id=held)
        self.sql("INSERT INTO native_chain_holds(network,height,expected,observed,detected) VALUES('BSC',888,'test-before','test-after',1)")
        oid,_=self.match()
        self.assertEqual(self.detail(self.b,oid)['items'][0]['commission']['bnbDiscount']['reason'],'chain')
        self.assertEqual(self.wallet(self.b,'spot','BNB'),1)
        self.assertEqual(self.audit()['standard'],2)
