"""Charge both sides of real matches, pin published terms and replay the money independently."""
import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal

from fixture import Instance
from test_platform import PlatformCase


class TradingCommissions(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f=Instance().__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.admin=self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        self.agent=self.f.api('/login',data=self.f.staff['客服坐席'])['token']

    def policy(self,venue='spot',symbol='ETH'):
        return self.f.api('/market?venue='+venue+'&symbol='+symbol)['rules']['feeSchedule']

    def publish(self,maker,taker,venue='spot',symbol='ETH',expected=None,**kwargs):
        if expected is None:expected=self.policy(venue,symbol)['revision']
        return self.f.cmd(self.admin,'set_trade_fees',venue=venue,symbol=symbol,makerPpm=maker,takerPpm=taker,expected=expected,**kwargs)

    def trader(self,name,amount,asset='USDT',wallet='spot'):
        t,uid,_=self.user(name)
        self.credit(t,amount,native=asset=='ETH')
        self.move(t,wallet,amount,asset=asset)
        return t,uid

    def receipt(self,token,oid,extra=''):
        return self.f.api('/orders/receipt?order='+oid+extra,token)

    def audit_fees(self):
        r=self.f.api('/fees/audit',self.admin)
        self.assertEqual(r['mismatches'],0,r)
        self.f.cli('audit-trade-fees')
        return r

    def sql(self,statement,args=()):
        with closing(sqlite3.connect(self.f.db)) as db,db:
            return db.execute(statement,args).fetchall()

    def test_legacy_maker_current_taker_then_resting_maker_and_operator_reprice(self):
        buyer,uid=self.trader('fee-buyer',1000);seller,_=self.trader('fee-seller',1,'ETH')
        old=self.order(seller,'sell','.01',2000)['id']
        self.assertEqual(self.policy()['revision'],'0')
        for token in (buyer,self.agent):
            self.f.api('/fees/admin?venue=spot&symbol=ETH',token,want=403)
            self.f.api('/fees/audit',token,want=403)
            self.f.cmd(token,'set_trade_fees',venue='spot',symbol='ETH',makerPpm=500,takerPpm=1000,expected='0',want=403)
        self.f.api('/fees/audit',want=401)
        key=uuid.uuid4().hex
        with ThreadPoolExecutor(4) as pool:
            policies=list(pool.map(lambda _:self.publish(500,1000,expected='0',nonce=key),range(4)))
        self.assertEqual(len({x['revision'] for x in policies}),1)
        one=policies[0]['revision']
        self.publish(500,900,expected='0',want=422)
        buy=self.order(buyer,'buy','.03',2000,feeRevision=one)['id']
        ticket_id=self.f.cmd(buyer,'ticket',receipt={'type':'order','id':buy},body='核对此时的部分成交手续费')['id']
        two=self.publish(1500,2000)['revision']
        self.order(seller,'sell','.02',1990,feeRevision=one,want=422)
        ticket=dict(venue='spot',symbol='ETH',side='sell',type='limit',quantity='.02',price='1990',feeRevision=two)
        nonce=uuid.uuid4().hex
        placed=self.f.cmd(seller,'order',**ticket,nonce=nonce)
        d=self.receipt(buyer,buy)
        self.assertEqual(d['detail']['commission']['paid'],'0.00002')
        self.assertEqual([(i['role'],i['commission']['ratePpm'],i['commission']['paid']) for i in d['items']],
                         [('maker',500,'0.00001'),('taker',1000,'0.00001')])
        self.assertEqual(self.receipt(seller,old)['detail']['commission']['paid'],'0')
        self.assertEqual(self.receipt(seller,placed['id'])['detail']['commission']['paid'],'0.08')
        card=self.f.api('/tickets/'+ticket_id+'/messages',buyer)['caseReceipt']
        self.assertEqual((card['initial']['commission']['paid'],card['current']['commission']['paid']),('0.00001','0.00002'))
        self.assertEqual(self.wallet(buyer,'spot','ETH'),Decimal('.02998'))
        self.assertEqual(self.wallet(seller,'spot'),Decimal('59.92'))
        self.f.api('/orders/receipt?order='+buy,seller,want=422)
        desk=self.f.api('/fees/admin?venue=spot&symbol=ETH',self.admin)
        self.assertEqual(desk['current']['revision'],two)
        self.assertEqual(desk['balances'],[{'asset':'ETH','amount':'0.00002'},{'asset':'USDT','amount':'0.08'}])
        self.f.stop();self.f.start()
        self.assertEqual(self.f.cmd(seller,'order',**ticket,nonce=nonce),placed)
        self.assertEqual(self.receipt(buyer,buy)['items'],d['items'])
        self.assertEqual(self.audit_fees()['entries'],3)

    def test_futures_open_buffers_fill_release_close_cash_cap_and_witness(self):
        long,uid=self.trader('fee-long','10.05',wallet='futures')
        short,_=self.trader('fee-short',200,wallet='futures')
        maker,_=self.trader('fee-maker',200,wallet='futures')
        rev=self.publish(200,500,'perp','SOL')['revision']
        def post(u,side,q,p,**opts):
            return self.order(u,side,q,p,sym='SOL',venue='perp',leverage=10,**opts)
        order=post(long,'buy',1,100)
        self.assertEqual(self.wallet(long,'futures',field='held'),Decimal('10.05'))
        post(short,'sell',1,100)
        self.assertEqual((self.wallet(long,'futures'),self.wallet(long,'futures',field='held')),(Decimal('.03'),10))
        self.assertEqual(self.receipt(long,order['id'])['detail']['commission']['paid'],'0.02')
        lot=self.f.api('/positions/risk?symbol=SOLUSDT',long)['selected']['id']
        high=self.publish(200,1000,'perp','SOL')['revision']
        post(maker,'buy',1,90)
        out=post(long,'sell',1,90,contract=lot,intent='close',feeRevision=high)
        r=self.receipt(long,out['id'])
        self.assertEqual((r['items'][0]['commission']['paid'],r['items'][0]['commission']['waived']),('0.03','0.06'))
        settlement=r['items'][0]['settlement']
        self.assertEqual((settlement['margin'],settlement['realizedPnl'],settlement['fee'],settlement['waived'],settlement['walletChange'],settlement['returnMovement']),
                         ('10','-10','0.03','0.06','-0.03',None))
        self.assertEqual(self.f.api('/positions/settlements/audit',self.admin)['mismatches'],0)
        self.assertEqual(self.wallet(long,'futures'),0)
        self.assertEqual(self.wallet(long,'futures',field='held'),0)
        self.audit_fees()
        self.sql("UPDATE trade_fill_fees SET available=available+1 WHERE order_id=?",(out['id'],))
        self.assertGreater(self.f.api('/fees/audit',self.admin)['mismatches'],0)

    def test_fragmented_fills_carry_subatom_and_failure_rolls_back_fok(self):
        buyer,_=self.trader('fee-fragments',200);seller,_=self.trader('fee-fractions-seller',1,'ETH')
        self.publish(30,100)
        bid=self.order(buyer,'buy','.0005',50000)['id']
        for _ in range(3):self.order(seller,'sell','.0001',50000)
        self.assertEqual(self.receipt(buyer,bid)['detail']['commission']['paid'],'0')
        self.sql("""CREATE TRIGGER fixture_fee_fault BEFORE INSERT ON movements WHEN NEW.reason='平台成交手续费'
            BEGIN SELECT RAISE(ABORT,'temporary posting failure'); END""")
        key=uuid.uuid4().hex
        body=dict(venue='spot',symbol='ETH',side='sell',type='limit',price='50000',quantity='.0002',timeInForce='FOK')
        self.f.cmd(seller,'order',nonce=key,**body,want=500)
        self.assertEqual(len(self.receipt(buyer,bid)['items']),3)
        self.assertEqual(self.sql('SELECT remainder FROM trade_order_fees WHERE order_id=?',(bid,)),[(900000,)])
        self.sql('DROP TRIGGER fixture_fee_fault')
        accepted=self.f.cmd(seller,'order',nonce=key,**body)
        self.assertEqual(accepted['state'],'filled')
        self.assertEqual(self.receipt(buyer,bid)['detail']['commission']['paid'],'0.00000001')
        self.assertEqual(self.sql('SELECT remainder FROM trade_order_fees WHERE order_id=?',(bid,)),[(500000,)])
        self.assertEqual(self.audit_fees()['entries'],8)

    def test_staff_ledger_pages_whole_fills_and_keeps_a_stable_cursor(self):
        user,_=self.trader('fee-pages',1000)
        maker,_=self.trader('fee-pages-maker',1,'ETH')
        self.publish(500,1000)
        path='/fees/entries?venue=spot&symbol=ETH'
        self.f.api(path,want=401)
        self.f.api(path,user,want=403)
        self.f.api(path,self.agent,want=403)
        self.order(maker,'sell','.23',2000)
        for _ in range(22):self.order(user,'buy','.01',2000)
        first=self.f.api(path,self.admin)
        self.assertEqual(len(first['items']),40)
        self.order(user,'buy','.01',2000)
        second=self.f.api(path+'&before='+first['next'],self.admin)
        self.assertIsNone(second['next'])
        history=first['items']+second['items']
        self.assertEqual(len(history),44)
        for buy,sell in zip(history[::2],history[1::2]):
            self.assertEqual((buy['fill'],buy['asset'],buy['paid'],buy['role']),(sell['fill'],'ETH','0.00001','taker'))
            self.assertEqual((sell['asset'],sell['paid'],sell['role']),('USDT','0.01','maker'))
        self.assertEqual(len({x['journal'] for x in history}),44)
        self.assertEqual(self.f.api('/fees/entries?venue=perp&symbol=ETH',self.admin)['items'],[])
        self.assertEqual(self.audit_fees()['entries'],46)

    def test_spot_condition_and_contract_exit_keep_their_confirmed_schedule(self):
        seller,_=self.trader('fee-oco',1,'ETH');buyer,_=self.trader('fee-oco-bid',5000)
        actor,_=self.trader('fee-oco-print',1,'ETH')
        self.order(seller,'sell','.01',2000);self.order(buyer,'buy','.01',2000)
        one=self.publish(400,1000)['revision']
        plan=self.f.cmd(seller,'spot_condition',symbol='ETH',wallet='spot',side='sell',quantity='.05',feeRevision=one,
                        takeProfit=None,stopLoss={'execution':'market','trigger':'1990','price':'1980'})['id']
        self.publish(1200,4000)
        self.order(buyer,'buy','.06',1985);self.order(actor,'sell','.01',1985)
        child=self.sql("SELECT child_id FROM spot_plans WHERE id=?",(plan,))[0][0]
        fee=self.receipt(seller,child)['items'][0]['commission']
        self.assertEqual((fee['revision'],fee['paid'],fee['ratePpm']),(one,'0.09925',1000))
        fund,_=self.trader('fee-exit',200,wallet='futures');peer,_=self.trader('fee-exit-s',200,wallet='futures')
        liquidity,_=self.trader('fee-exit-m',300,wallet='futures')
        def sol(t,s,q,p):return self.order(t,s,q,p,sym='SOL',venue='perp',leverage=5)
        rev=self.publish(100,500,'perp','SOL')['revision']
        sol(fund,'buy',1,100);sol(peer,'sell',1,100)
        lot=self.f.api('/positions/risk?symbol=SOLUSDT',fund)['selected']['id']
        exit_id=self.f.cmd(fund,'position_exit',symbol='SOL',contract=lot,workingType='mark',sizeMode='fixed',quantity='.5',
                    takeProfit={'trigger':'104','execution':'limit','price':'104'},stopLoss=None,feeRevision=rev)['id']
        quote=self.f.api('/positions/close-all/quote',fund)
        self.publish(100,1500,'perp','SOL')
        self.f.cmd(fund,'position_close_all',authorization=quote['authorization'],want=422)
        sol(liquidity,'buy','.5',105)
        self.f.prices['SOL']=105
        self.wait_for(lambda:self.sql('SELECT order_id FROM exit_plans WHERE id=?',(exit_id,))[0][0])
        oid=self.sql('SELECT order_id FROM exit_plans WHERE id=?',(exit_id,))[0][0]
        self.assertEqual(self.receipt(fund,oid)['detail']['commission']['paid'],'0.02625')
        sol(liquidity,'buy','.5',105)
        new=self.f.api('/positions/close-all/quote',fund)
        self.f.cmd(fund,'position_close_all',authorization=new['authorization'])
        self.wait_for(lambda:self.f.api('/positions/risk?symbol=SOLUSDT',fund)['count']==0)
        self.audit_fees()

    def test_margin_auto_repay_uses_only_net_received_asset(self):
        user,uid=self.trader('fee-borrower',2000,wallet='margin:ETH')
        seller,_=self.trader('fee-margin-maker',1,'ETH')
        self.credit(self.admin,1,native=True)
        self.f.cmd(self.admin,'fund_pool',asset='ETH',quantity='1')
        self.f.cmd(user,'borrow',symbol='ETH',asset='ETH',quantity='.2')
        self.publish(500,1000)
        self.order(seller,'sell','.1',2000)
        bought=self.order(user,'buy','.1',2000,wallet='margin',sideEffectType='AUTO_REPAY')
        r=self.receipt(user,bought['id'])
        self.assertEqual(r['detail']['commission']['paid'],'0.0001')
        self.assertEqual(self.sql("SELECT principal FROM loans WHERE uid=? AND asset='ETH'",(uid,))[0][0],10_010_000)
        card=self.f.api('/tickets/receipt',user,{'type':'order','id':bought['id']})
        self.assertIn('0.0001',json.dumps(card))
        self.audit_fees()

    def test_zero_publication_and_maximum_rate_keep_receipts_and_reject_invalid_terms(self):
        buyer,_=self.trader('fee-rate-edge',1000)
        seller,_=self.trader('fee-rate-edge-maker',1,'ETH')
        for invalid in (-1,1_000_001,0.5,'500'):
            self.publish(invalid,500,want=422)
        self.assertEqual(self.policy()['revision'],'0')
        full=self.publish(1_000_000,500)['revision']
        maker=self.order(seller,'sell','.02',2000)['id']
        zero=self.publish(0,0)['revision']
        self.order(buyer,'buy','.02',2000,feeRevision=full,want=422)
        taker=self.order(buyer,'buy','.02',2000,feeRevision=zero)['id']
        old=self.receipt(seller,maker)['items'][0]['commission']
        free=self.receipt(buyer,taker)['items'][0]['commission']
        self.assertEqual((old['paid'],old['ratePpm'],free['paid'],free['revision']),('40',1_000_000,'0',zero))
        self.assertEqual(self.wallet(seller,'spot'),0)
        self.assertEqual(self.wallet(buyer,'spot','ETH'),Decimal('.02'))
        self.assertEqual(self.audit_fees()['entries'],2)

    def test_perp_requeue_changes_future_fees_expiry_and_refunds_use_total_reserve(self):
        a,_=self.trader('fee-edit',1000,wallet='futures');b,_=self.trader('fee-edit-peer',1000,wallet='futures')
        one=self.publish(100,500,'perp','SOL')['revision']
        def order(u,s,q,p,**opts):
            return self.order(u,s,q,p,venue='perp',sym='SOL',leverage=10,**opts)
        oid=order(a,'buy',2,100)['id']
        order(b,'sell','.5',100)
        two=self.publish(200,1000,'perp','SOL')['revision']
        old=next(o for o in self.me(a)['orders'] if o['id']==oid)
        change=dict(id=oid,venue='perp',symbol='SOL',wallet='futures',remaining='1.5',price='101',
                    expected={'revision':old['edit_revision'],'price':old['price'],'remaining':old['remaining'],'quantity':old['quantity']})
        self.f.cmd(a,'amend_order',**change,feeRevision=one,want=422)
        self.f.cmd(a,'amend_order',**change,feeRevision=two)
        order(b,'sell','.5',101)
        self.f.cmd(a,'cancel_order',id=oid)
        data=self.receipt(a,oid)
        self.assertEqual([(x['commission']['revision'],x['commission']['paid']) for x in data['items']],[(two,'0.0101'),(one,'0.005')])
        self.assertEqual(self.wallet(a,'futures',field='held'),Decimal('10.05'))
        self.assertEqual(self.wallet(a,'futures'),Decimal('989.9349'))
        self.assertEqual(data['detail']['commission']['paid'],'0.0151')
        # A maker-only order which would cross never charges either participant.
        ask=order(b,'sell','.1',102)['id']
        before=self.sql('SELECT COUNT(*) FROM trade_fill_fees')
        order(a,'buy','.1',102,timeInForce='GTX',want=422)
        self.assertEqual(self.sql('SELECT COUNT(*) FROM trade_fill_fees'),before)
        self.f.cmd(b,'cancel_order',id=ask)
        resting=order(a,'buy','.5',99)['id']
        prevented=order(a,'sell','.5',98,selfTradePreventionMode='EXPIRE_BOTH')
        self.assertEqual(prevented['state'],'expired_in_match')
        self.assertEqual(self.receipt(a,resting)['detail']['commission']['paid'],'0')
        self.assertEqual(self.sql('SELECT COUNT(*) FROM trade_fill_fees'),before)
        self.assertEqual(self.wallet(a,'futures',field='held'),Decimal('10.05'))
        timed=order(a,'buy',1,99,timeInForce='GTD',goodTillDate=(int(time.time())+900)*1000)['id']
        order(b,'sell','.25',99)
        from test_order_deadlines import OrderDeadlines
        OrderDeadlines.earlier(self,[timed],int(time.time())*1000)
        self.wait_for(lambda:self.receipt(a,timed)['detail']['state']=='expired')
        expired=self.receipt(a,timed)['detail']
        self.assertEqual((expired['commission']['paid'],expired['expiry']['released']),('0.00495','7.49925'))
        self.assertEqual(self.wallet(a,'futures',field='held'),Decimal('12.525'))
        self.audit_fees()
