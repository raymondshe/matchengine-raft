"""Exercise quote-sized markets through the public writer, private receipts and exact ledgers."""
import json
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command

PREVIEW = '/orders/quote-market'
AUDIT = PREVIEW + '/audit'


def ticket(side='buy', cash='100', price='2000', **extra):
    return dict(venue='spot', type='market', wallet='spot', symbol='ETH', side=side,
                price=price, quoteOrderQty=cash) | extra


class QuoteMarket(ExpressCase):
    def setUp(self):
        super().setUp()
        self.b, self.bid, self.creds = self.user('quote-b')
        self.s, self.sid, _ = self.user('quote-s')
        self.credit(self.b, 1500)
        self.move(self.b, 'spot', 1000)
        self.credit(self.s, 1, native=True)
        self.move(self.s, 'spot', 1, 'ETH')

    def read(self, token, body, want=200):
        return self.f.api(PREVIEW, token, body, want=want)

    def send(self, token, body, want=200, nonce=None):
        return self.f.cmd(token, 'order', want=want, nonce=nonce, **body)

    def check(self, count):
        a=self.f.api(AUDIT,self.admin)
        self.assertEqual((a['available'], a['orders'], a['issues'], a['mismatches']), (True,count,[],0))
        self.assertEqual(command(self.f,'audit-quote-market'),a)
        for name in ('audit-wallets', 'audit-spot-settlements','audit-trade-fees'):
            self.assertEqual(command(self.f,name)['mismatches'],0)

    def test_multiple_prices_fee_dust_private_receipt_customer_support_and_kline(self):
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol='ETH',expected='0',makerPpm=500,takerPpm=1000)
        self.order(self.s,'sell','.02',1990)
        self.order(self.s,'sell','.1',2000)
        t=ticket(cash='100.01')
        sim=self.read(self.b,t)
        self.assertEqual((sim['base'],sim['gross'],sim['unfilled'],sim['fee'],sim['net'],sim['levels']),
                         ('0.0501','100','0.01','0.0000501','0.0500499',
                          [dict(price='1990',quantity='0.02'),dict(price='2000',quantity='0.0301')]))
        self.assertEqual(sim['outcome'],'step')
        r=self.send(self.b,t | dict(feeRevision=sim['feeSchedule']['revision']))
        q=r['quoteOrder']
        self.assertEqual((r['state'],q['gross'],q['returned'],q['net'],q['feeAsset']),('filled','100','0.01','0.0500499','ETH'))
        self.assertEqual(self.wallet(self.b,'spot'),900)
        self.assertEqual(self.wallet(self.b,'spot','ETH'),D(q['net']))
        page=self.f.api('/orders/receipt?order='+r['id'],self.b)
        self.assertEqual(page['detail']['quoteOrder'],q)
        self.assertEqual(self.f.api('/orders/history',self.b)['items'][0]['quoteOrder'],q)
        for fill in page['items']:
            path='/spot/settlements/receipt?order='+r['id']+'&fill='+fill['seq']
            self.assertEqual(self.f.api(path,self.b)['quoteOrder'],q)
            self.f.api(path,self.s,want=422)
            self.assertEqual(self.f.api('/orders/receipt?order='+r['id']+'&fill='+fill['seq'],self.b)['detail']['quoteOrder'],q)
        ref=dict(type='order',id=r['id'])
        chat=self.f.cmd(self.b,'ticket',receipt=ref,body='核对金额和实际到账')['id']
        self.f.cmd(self.support,'claim_ticket',id=chat)
        self.assertEqual(command(self.f,'audit-support')['mismatches'],0)
        self.f.api(AUDIT,self.s,want=403)
        self.check(1)

    def test_sell_cap_rejects_changed_book_then_receives_net_usdt(self):
        bid=self.order(self.b,'buy','.05',2000)['id']
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol='ETH',expected='0',makerPpm=0,takerPpm=1000)
        t=ticket('sell',price='1900')
        sim=self.read(self.s,t)
        self.assertEqual((sim['sizedBase'],sim['gross'],sim['net']),('0.05','100','99.9'))
        self.f.cmd(self.b,'cancel_order',id=bid)
        self.order(self.b,'buy','.08',1900)
        self.assertIn('已确认上限',self.send(self.s,t|dict(maxSellQuantity='0.05'),422)['error'])
        self.assertEqual(self.wallet(self.s,'spot','ETH'),1)
        newer=self.read(self.s,t)
        r=self.send(self.s,t|dict(maxSellQuantity=newer['sizedBase']))
        q=r['quoteOrder']
        self.assertEqual((q['maxSellQuantity'],q['gross'],q['unfilled'],q['fee'],q['net']),('0.0526','99.94','0.06','0.09994','99.84006'))
        self.assertEqual(self.wallet(self.s,'spot'),D(q['net']))
        self.check(1)

    def test_partial_only_real_liquidity_and_protection_price(self):
        self.order(self.s,'sell','.03',2000)
        expensive=self.order(self.s,'sell','.02',2010)['id']
        r=self.send(self.b,ticket())
        self.assertEqual((r['state'],r['filled'],r['remaining']),('expired','0.03','0'))
        self.assertEqual((r['quoteOrder']['outcome'],r['quoteOrder']['returned'],r['quoteOrder']['unfilled']),('liquidity','40','40'))
        self.assertEqual(self.wallet(self.b,'spot'),940)
        self.assertEqual(self.wallet(self.b,'spot',field='held'),0)
        self.assertEqual(self.f.api('/orders/receipt?order='+expensive,self.s)['detail']['state'],'open')
        self.assertEqual(self.read(self.b,ticket())['sizedBase'],'0')
        self.send(self.b,ticket(),422)
        self.check(1)

    def test_invalid_or_underfunded_requests_are_atomic(self):
        self.order(self.s,'sell','.1',2000)
        for body in (ticket(cash='4.99999999'),ticket(quantity='0.01'),ticket(venue='perp'),
                     ticket(type='limit'),ticket(maxSellQuantity='0.1'),ticket('sell',maxSellQuantity='0.00101'),
                     ticket(quoteOrderQty=None),ticket(price='2000.005'),ticket(timeInForce='IOC'),
                     ticket(cash='1000.00000001'),ticket(feeRevision='99')):
            self.send(self.b,body,422)
        self.send(self.b,dict(venue='spot',type='market',symbol='ETH',side='buy',price='2000',quantity='0.01',maxSellQuantity='0.02'),422)
        self.read('',ticket(),401);self.read(self.b,ticket(quantity='0.1'),422)
        self.read(self.b,ticket(type='limit'),422)
        self.assertEqual(self.wallet(self.b,'spot'),1000)
        self.check(0)

    def test_cross_writer_replay_posted_once_and_historical_receipt_survives_restart(self):
        self.order(self.s,'sell','.1',2000)
        nonce=uuid.uuid4().hex
        with second_service(self.f) as other, ThreadPoolExecutor(8) as pool:
            def place(i):
                return (self.f if i%2 else other).cmd(self.b,'order',nonce=nonce,**ticket())
            results=list(pool.map(place,range(8)))
        self.assertTrue(all(r==results[0] for r in results))
        self.send(self.b,ticket(cash='101'),(409,422),nonce)
        self.f.stop();self.f.start()
        self.assertEqual(self.send(self.b,ticket(),nonce=nonce),results[0])
        self.assertEqual(self.wallet(self.b,'spot'),900)
        self.check(1)

    def test_self_trade_modes_never_post_a_fill_between_same_account(self):
        self.credit(self.b,1,native=True);self.move(self.b,'spot',1,'ETH')
        for mode in ('EXPIRE_TAKER','EXPIRE_BOTH','DECREMENT','EXPIRE_MAKER'):
            own=self.order(self.b,'sell','.01',1950)['id']
            external=self.order(self.s,'sell','.05',2000)['id']
            t=ticket(selfTradePreventionMode=mode)
            p=self.read(self.b,t);r=self.send(self.b,t);q=r['quoteOrder']
            self.assertEqual(q['gross'],p['gross'])
            self.assertEqual(r['filled'],q['baseFilled'])
            self.assertEqual(q['preventedQuote'],'19.5' if mode=='DECREMENT' else '0')
            self.assertEqual(self.wallet(self.b,'spot',field='held'),0)
            for who,oid in ((self.b,own),(self.s,external)):
                if self.f.api('/orders/receipt?order='+oid,who)['detail']['state']=='open':
                    self.f.cmd(who,'cancel_order',id=oid)
        self.check(4)

    def test_margin_borrow_refunds_only_unused_authorized_funds(self):
        self.credit(self.admin,100);self.f.cmd(self.admin,'fund_pool',asset='USDT',quantity='100')
        self.move(self.b,'margin:ETH',100)
        self.order(self.s,'sell','.02',2000)
        t=ticket(cash='130',wallet='margin',sideEffectType='AUTO_BORROW_REPAY',autoRepayAtCancel=True)
        sim=self.read(self.b,t)
        self.assertEqual((sim['wallet'],sim['locked'],sim['shortfall']),('margin:ETH','130','30'))
        self.send(self.b,t|dict(maxBorrow='29'),422)
        r=self.send(self.b,t|dict(maxBorrow='30'));q=r['quoteOrder']
        self.assertEqual((q['gross'],q['returned'],q['net']),('40','90','0.02'))
        self.assertEqual(self.wallet(self.b,'margin:ETH'),60)
        self.assertEqual(self.wallet(self.b,'margin:ETH',field='held'),0)
        self.check(1)

    def test_audit_detects_altered_response_and_missing_immutable_authorization(self):
        self.order(self.s,'sell','.05',2000);r=self.send(self.b,ticket())
        oid=r['id'];self.check(1)
        with closing(sqlite3.connect(self.f.db)) as db:
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute('UPDATE spot_quote_orders SET gross=0 WHERE order_id=?',(oid,))
            db.execute("UPDATE commands SET result=json_set(result,'$.quoteOrder.net','1') WHERE uid=? AND json_extract(result,'$.id')=?",(self.bid,oid));db.commit()
        bad=self.f.api(AUDIT,self.admin);self.assertEqual(bad['mismatches'],1)
        self.assertEqual(bad['issues'][0]['id'],oid)
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute('DROP TRIGGER spot_quote_keep')
            db.execute('DELETE FROM spot_quote_orders')
            db.execute("CREATE TRIGGER spot_quote_keep BEFORE DELETE ON spot_quote_orders BEGIN SELECT RAISE(ABORT,'retained'); END")
            db.commit()
        self.assertGreater(self.f.api(AUDIT,self.admin)['mismatches'],0)

    def test_four_markets_both_directions_follow_the_actual_symbol_lot(self):
        from native_fixture import NativeFixture
        from test_isolated_markets import IsolatedMarketCase
        self.node=NativeFixture(self.f);self.addCleanup(self.node.close)
        for coin,px,size,half in [('BTC','60000','0.0004','0.0002'),('ETH','2000','0.012','0.006'),
                                 ('SOL','100','0.24','0.12'),('BNB','400','0.06','0.03')]:
            if coin!='ETH':
                IsolatedMarketCase.base_deposit(self,self.s,coin,size)
                self.move(self.s,'spot',size,coin)
            self.order(self.s,'sell',size,px,sym=coin)
            buy=ticket(symbol=coin,price=px,cash='24')
            self.assertEqual(self.read(self.b,buy)['base'],size)
            self.assertEqual(self.send(self.b,buy)['quoteOrder']['gross'],'24')
            self.order(self.s,'buy',half,px,sym=coin)
            sell=ticket('sell','12',px,symbol=coin)
            self.assertEqual(self.read(self.b,sell)['base'],half)
            q=self.send(self.b,sell|dict(maxSellQuantity=half))['quoteOrder']
            self.assertEqual((q['gross'],q['returned'],q['feeAsset'],q['net']),('12','0','USDT','12'))
        self.check(8)

    def test_large_book_paginates_beyond_128_makers_and_reports_all_levels(self):
        from test_order_limits import rules,counts
        rules(self.f,self.admin,counts(200))
        for i in range(130):
            self.order(self.s,'sell','.003',str(D(1900)+D(i)/100))
        target=sum((D(1900)+D(i)/100)*D('.003') for i in range(130))
        t=ticket(cash=format(target,'f').rstrip('0'))
        p=self.read(self.b,t)
        self.assertEqual((p['levelCount'],len(p['levels']),D(p['gross']),p['base']),(130,12,target,'0.39'))
        r=self.send(self.b,t)
        self.assertEqual((r['state'],D(r['quoteOrder']['gross']),r['quoteOrder']['baseFilled']),('filled',target,'0.39'))
        self.check(1)

    def test_stale_fee_revision_freeze_and_full_fee(self):
        self.order(self.s,'sell','.1',2000)
        t=ticket()
        old=self.read(self.b,t)['feeSchedule']['revision']
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol='ETH',expected=old,makerPpm=0,takerPpm=1000000)
        self.send(self.b,t|dict(feeRevision=old),422)
        self.f.cmd(self.admin,'user_control',target=self.bid,field='frozen',value=True,reason='核对设备状态')
        self.read(self.b,t,want=(403,422));self.send(self.b,t,want=(403,422))
        self.f.cmd(self.admin,'user_control',target=self.bid,field='frozen',value=False,reason='核对完毕')
        p=self.read(self.b,t)
        r=self.send(self.b,t|dict(feeRevision=p['feeSchedule']['revision']))['quoteOrder']
        self.assertEqual((r['fee'],r['net'],r['gross']),('0.05','0','100'))
        self.check(1)

    def test_confirmed_device_change_rejects_old_preview_and_write_on_both_servers(self):
        from test_email_security import new_device
        self.order(self.s,'sell','.06',2000)
        t=ticket()
        old_preview=self.read(self.b,t)
        other_device=new_device()
        self.assertEqual(self.f.api('/login',data=self.creds,device=other_device),{'step':'verify_device'})
        proof=self.f.email_proof('device',self.creds,other_device)
        with second_service(self.f) as peer:
            token=peer.api('/login',data={**self.creds,**proof},device=other_device)['token']
            self.assertTrue(token)
            for service in (self.f,peer):
                service.api(PREVIEW,self.b,t,want=401)
                service.cmd(self.b,'order',want=401,**t)
            self.assertEqual(self.f.api(PREVIEW,token,t,device=other_device)['gross'],old_preview['gross'])
            new=peer.api('/command',token,{'kind':'order',**t},nonce=uuid.uuid4().hex,device=other_device)
            self.assertEqual(new['quoteOrder']['gross'],'100')
        self.check(1)

    def test_conditional_maker_leaves_mid_order_and_cash_target_determines_completion(self):
        from test_spot_conditions import leg
        for requested,outcome in [('40','target'),('40.01','step')]:
            self.order(self.s,'sell','.006',1950)
            self.order(self.b,'buy','.006',1950)
            self.f.cmd(self.s,'spot_condition',symbol='ETH',wallet='spot',side='sell',quantity='.05',
                       takeProfit=leg('maker',2000),stopLoss=leg('market',1850,1910))
            self.order(self.s,'sell','.01',1900)
            expensive=self.order(self.s,'sell','.1',2100)['id']
            t=ticket(cash=requested,price='2100')
            p=self.read(self.b,t)
            self.assertEqual((p['sizedBase'],p['gross']),('0.0205','40'))
            result=self.send(self.b,t)
            q=result['quoteOrder']
            self.assertEqual((q['gross'],q['baseFilled'],q['outcome']),('40','0.02',outcome))
            self.assertEqual((result['state'],result['remaining']),('filled','0.0005'))
            self.assertEqual((q['sizedBase'],D(q['returned']),D(q['unfilled'])),('0.0205',D(requested)-40,D(requested)-40))
            detail=self.f.api('/orders/receipt?order='+result['id'],self.b)['detail']
            self.assertEqual((detail['state'],detail['quantity'],detail['filled'],detail['quoteOrder']),('filled','0.0205','0.02',q))
            self.assertEqual(self.wallet(self.b,'spot',field='held'),0)
            self.f.cmd(self.s,'cancel_order',id=expensive)
        self.check(2)
