"""USD-M BNB fees through funding, matching, wallet postings and scoped receipts."""
from contextlib import closing
from decimal import Decimal as D
import sqlite3
import uuid
from urllib.parse import urlencode

from fixture import Instance
from native_fixture import NativeFixture
from test_platform import PlatformCase


class FuturesBnbFees(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.node = NativeFixture(self.f)
        self.addCleanup(self.node.close)
        self.admin = self.f.api('/login', data=self.f.staff['平台管理员'])['token']
        self.agent = self.f.api('/login', data=self.f.staff['客服坐席'])['token']
        self.long, self.uid, _ = self.user('futures-bnb-long')
        self.short, _, _ = self.user('futures-bnb-short')
        self.maker, _, _ = self.user('futures-bnb-maker')
        for token in (self.short, self.maker):
            self.fund(token, 1000)
        self.f.cmd(self.admin, 'set_trade_fees', venue='perp', symbol='SOL', makerPpm=200, takerPpm=500, expected='0')
        self.wait_for(lambda: self.f.api('/market?venue=perp&symbol=SOL')['mark'] is not None)

    def fund(self, token, qty):
        self.credit(token, qty)
        self.move(token, 'futures', qty)

    def bnb(self, token, uid, wallet='futures'):
        addr = self.node.assign(self, token, 'BSC', uid)
        tx = self.node.create('BSC', addr, 10**18, auto=False)
        self.assertEqual(self.f.verify(token, 'BSC', tx)['amount'], '1')
        self.move(token, wallet, 1, 'BNB')

    def post(self, token, side, qty, price=100, **extra):
        return self.order(token, side, qty, price, sym='SOL', venue='perp', leverage=10, **extra)['id']

    def setting(self, token, enabled=True, futures=True):
        data = self.f.api('/fees/bnb', token)
        scope = data['futures'] if futures else data
        return self.f.cmd(token, 'set_perp_bnb_fee' if futures else 'set_bnb_fee', enabled=enabled, expected=scope['revision'])

    def order_detail(self, token, order):
        return self.f.api('/orders/receipt?order=' + order, token)

    def proof(self, token, order, fill, want=200, **extra):
        return self.f.api('/fees/bnb/futures/receipt?' + urlencode(dict(order=order, fill=fill, **extra)), token, want=want)

    def audit(self):
        check = self.f.api('/fees/audit', self.admin)
        self.assertEqual(check['mismatches'], 0, check['issues'])
        for cmd in ('audit-trade-fees', 'audit-perp-closes', 'audit-wallets', 'audit-support'):
            self.f.cli(cmd)

    def test_fill_time_preferences_use_separate_wallets_and_reconcile_partial_fills(self):
        self.fund(self.long, 200)
        self.bnb(self.long, self.uid)
        rev = self.setting(self.long)['futures']['revision']
        self.assertFalse(self.f.api('/fees/bnb', self.long)['enabled'])
        self.f.cmd(self.long, 'set_perp_bnb_fee', enabled=False, expected='0', want=422)
        self.setting(self.long, True, futures=False)
        order = self.post(self.long, 'buy', 2)
        self.post(self.short, 'sell', 1)
        self.setting(self.long, False)
        self.assertTrue(self.f.api('/fees/bnb', self.long)['enabled'])
        self.post(self.short, 'sell', 1)
        result = self.order_detail(self.long, order)
        items = sorted(result['items'], key=lambda x:int(x['seq']))
        first, last = [x['commission'] for x in items]
        self.assertNotIn('bnbDiscount', last)
        self.assertEqual((last['asset'], last['paid']), ('USDT','0.02'))
        proof = first['bnbDiscount']
        self.assertEqual((proof['preference'], proof['wallet'], proof['discountPercent'], proof['standard']), (rev, 'futures', 10, '0.02'))
        self.assertEqual((first['asset'], first['paid'], proof['usdtPaid'], proof['usdtWaived']), ('BNB', '0.000045', '0', '0'))
        self.assertEqual(self.wallet(self.long,'futures','BNB'), D('0.999955'))
        self.assertEqual(self.wallet(self.long,'spot','BNB'), 0)
        fees = result['detail']['commission']['paidByAsset']
        self.assertEqual({row['asset']:row['amount'] for row in fees}, {'BNB':'0.000045','USDT':'0.02'})
        fill = items[0]['seq']
        receipt = self.proof(self.long,order,fill)
        self.assertEqual(len(receipt['movements']), 2)
        self.assertEqual(receipt['movements'][-1]['balance']['freeAfter'], '0.999955')
        self.assertEqual(self.proof(self.admin,order,fill,scope='platform'), receipt)
        self.proof(self.short,order,fill,want=422)
        self.proof(self.short,order,fill,want=403,scope='platform')
        case = self.f.cmd(self.long,'ticket',receipt={'type':'order','id':order},body='请核对合约钱包的 BNB 手续费')['id']
        self.proof(self.agent,order,fill,ticket=case,want=403)
        self.f.cmd(self.agent,'claim_ticket',id=case)
        restricted = self.proof(self.agent,order,fill,ticket=case)
        page = self.f.api('/fees/bnb/futures/fills?' + urlencode(dict(ticket=case,order=order)), self.agent)
        self.assertEqual(page['items'], [fill])
        self.assertEqual(restricted['discount'],proof)
        self.assertTrue(all('balance' not in m for m in restricted['movements']))
        self.proof(self.agent,order,fill,ticket=str(uuid.uuid4()),want=403)
        self.f.stop(); self.f.start()
        self.assertEqual(self.proof(self.long,order,fill),receipt)
        self.audit()

    def test_unfunded_futures_bnb_uses_native_close_waiver_even_when_spot_holds_bnb(self):
        self.fund(self.long,'10.05')
        self.bnb(self.long,self.uid,'spot')
        self.setting(self.long)
        opening=self.post(self.long,'buy',1)
        self.post(self.short,'sell',1)
        record=self.order_detail(self.long,opening)['items'][0]['commission']
        self.assertEqual((record['asset'], record['bnbDiscount']['reason']),('USDT','balance'))
        lot=self.f.api('/positions/risk?symbol=SOLUSDT',self.long)['selected']['id']
        self.post(self.maker,'buy',1,90)
        exit_order=self.post(self.long,'sell',1,90,intent='close',contract=lot)
        close=self.order_detail(self.long,exit_order)['items'][0]
        discount=close['commission']['bnbDiscount']
        self.assertEqual((discount['standard'],discount['usdtPaid'],discount['usdtWaived']),('0.045','0.03','0.015'))
        movements=self.proof(self.long,exit_order,close['seq'])['movements']
        self.assertEqual([(m['asset'],m['freeDelta']) for m in movements],[('USDT','-0.03')])
        self.assertEqual(self.wallet(self.long,'spot','BNB'),1)
        self.audit()

    def test_fully_funded_bnb_pays_entire_close_fee_when_native_cash_is_below_fee(self):
        self.fund(self.long,'10.05')
        self.bnb(self.long,self.uid)
        self.post(self.long,'buy',1)
        self.post(self.short,'sell',1)
        self.setting(self.long)
        lot=self.f.api('/positions/risk?symbol=SOLUSDT',self.long)['selected']['id']
        self.post(self.maker,'buy',1,90)
        out=self.post(self.long,'sell',1,90,intent='close',contract=lot)
        r=self.order_detail(self.long,out)
        close=r['items'][0]
        fee=close['commission']
        self.assertEqual((fee['paid'],fee['asset'],fee['waived']),('0.00010125','BNB','0'))
        self.assertEqual((fee['bnbDiscount']['usdtPaid'],fee['bnbDiscount']['usdtWaived']),('0','0'))
        self.assertEqual(self.wallet(self.long,'futures'),D('0.03'))
        settlement=close['settlement']
        self.assertEqual((settlement['fee'],settlement['bnbFee'],settlement['walletChange']),('0','0.00010125','0'))
        self.assertEqual(r['detail']['closeSettlement']['bnbFee'],fee['paid'])
        self.f.cmd(self.long,'ticket',receipt={'type':'order','id':out},body='核对已完成的平仓抵扣')
        card=self.f.api('/tickets/receipt',self.long,{'type':'order','id':out})
        self.assertEqual(card['current']['commission']['paidByAsset'],[{'asset':'BNB','amount':fee['paid']}])

        self.audit()
        with closing(sqlite3.connect(self.f.db)) as c,c:
            c.execute("UPDATE bnb_fee_fills SET bnb=bnb+1 WHERE order_id=?",(out,))
        self.assertGreater(self.f.api('/fees/audit',self.admin)['mismatches'],0)

    def test_bnb_can_be_transferred_back_but_does_not_supply_usdt_margin(self):
        self.bnb(self.long,self.uid)
        self.setting(self.long)
        self.order(self.long,'buy',1,100,venue='perp',sym='SOL',leverage=10,want=422)
        self.move(self.long,'spot','.4','BNB',source='futures')
        self.move(self.long,'margin:BNB','.1','BNB',source='futures')
        self.move(self.long,'margin:ETH','.1','BNB',source='futures',want=422)
        self.assertEqual(self.wallet(self.long,'futures','BNB'),D('.5'))
        self.assertEqual(self.f.api('/fees/bnb',self.long)['availableBnb'],'0.4')
        self.assertEqual(self.f.api('/fees/bnb',self.long)['futures']['availableBnb'],'0.5')
        self.assertEqual(self.f.api('/fees/bnb',self.long)['items'],[])
        self.audit()

    def test_both_sides_of_all_four_books_pay_bnb_once_even_after_a_rolled_back_fill(self):
        self.fund(self.long,1000)
        self.bnb(self.long,self.uid)
        short_uid=self.me(self.short)['user']['id']
        self.bnb(self.short,short_uid)
        for trader in (self.long,self.short):
            self.setting(trader)
        expected={self.long:D('1'),self.short:D('1')}
        for symbol, qty, price in [('BTC','0.001',60000),('ETH','0.01',2000),('BNB','0.1',400),('SOL','1',100)]:
            if symbol!='SOL':
                self.f.cmd(self.admin,'set_trade_fees',venue='perp',symbol=symbol,makerPpm=200,takerPpm=500,expected='0')
            passive=self.order(self.short,'sell',qty,price,sym=symbol,venue='perp',leverage=10)['id']
            terms=dict(kind='order',symbol=symbol,venue='perp',side='buy',type='limit',price=str(price),quantity=qty,leverage=10)
            nonce=uuid.uuid4().hex
            if symbol=='BNB':
                with closing(sqlite3.connect(self.f.db)) as db, db:
                    before=db.execute('SELECT count(*) FROM fills').fetchone()
                    db.execute("""CREATE TRIGGER qa_receipt_failure BEFORE INSERT ON bnb_fee_fills
                        WHEN (SELECT venue FROM orders WHERE id=NEW.order_id)='perp'
                        BEGIN SELECT RAISE(ABORT,'qa futures receipt not recorded'); END""")
                self.f.api('/command',self.long,terms,nonce,want=500)
                with closing(sqlite3.connect(self.f.db)) as db, db:
                    self.assertEqual(db.execute('SELECT count(*) FROM fills').fetchone(),before)
                    db.execute('DROP TRIGGER qa_receipt_failure')
                for trader, amount in expected.items():
                    self.assertEqual(self.wallet(trader,'futures','BNB'),amount)
            accepted=self.f.api('/command',self.long,terms,nonce)
            self.assertEqual(self.f.api('/command',self.long,terms,nonce),accepted)
            for who, oid, rate in ((self.short,passive,D('.0002')),(self.long,accepted['id'],D('.0005'))):
                entry=self.order_detail(who,oid)['items'][0]['commission']
                usdt=D(qty)*price*rate
                units=usdt*D('.9')/400
                self.assertEqual((entry['asset'],D(entry['paid'])),('BNB',units))
                self.assertEqual((entry['bnbDiscount']['standardAsset'],D(entry['bnbDiscount']['standard'])),('USDT',usdt))
                expected[who]-=units
                self.assertEqual(self.wallet(who,'futures','BNB'),expected[who])
        self.audit()
