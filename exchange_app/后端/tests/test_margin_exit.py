"""Authenticated isolated exits on real order books, temporary test ledgers only."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
import sqlite3
import uuid

from test_isolated_markets import IsolatedMarketCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command

BASE='/margin/exits'


def terms(symbol='ETH',mode='repay',settle='',sweep=False,bandBps=100):
    return dict(symbol=symbol,mode=mode,settle=settle,sweep=sweep,bandBps=bandBps)


def body(q):
    return dict(kind='margin_exit',terms=q['terms'],stamp=q['stamp'])


class Exits(IsolatedMarketCase):
    def quote(self,want=200,**fields):
        return self.f.api(BASE+'/preview',self.owner,terms(**fields),want=want)

    def post(self,q,nonce=None,want=200,token=None):
        return self.f.api('/command',token or self.owner,body(q),nonce or uuid.uuid4().hex,want=want)

    def loan(self,asset='USDT',quantity='150',symbol='ETH'):
        return self.f.cmd(self.owner,'borrow',asset=asset,symbol=symbol,quantity=str(quantity))

    def fees(self,symbol='ETH',taker=1000):
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol=symbol,makerPpm=0,takerPpm=taker,expected='0')

    def long(self):
        self.collateral('ETH',200)
        self.fund(500)
        self.loan()
        self.credit(self.book,1,native=True)
        self.move(self.book,'spot',1,'ETH')
        self.order(self.book,'sell','.15',2000)
        self.order(self.owner,'buy','.15',2000,wallet='margin:ETH')
        assert self.wallet(self.owner,'margin:ETH')==50

    def bids(self):
        return [self.order(self.book,'buy',q,p)['id'] for q,p in [('.04',2000),('.2',1998)]]

    def sql(self,sql,params=()):
        with closing(sqlite3.connect(self.f.db)) as db,db:
            return db.execute(sql,params).fetchall()

    def audit(self,count=1):
        report=self.f.api('/staff/ledger/audit',self.admin)
        self.assertEqual((report['marginExits'],report['mismatches']),(count,0),report['issues'])
        for check in ['audit-wallets','audit-isolated-margin','audit-trade-fees','audit-spot-settlements','audit-support']:
            self.f.cli(check)

    def test_sell_minimal_across_two_levels_and_keep_surplus(self):
        self.long()
        self.fees()
        self.bids()
        self.f.cmd(self.owner,'set_xlan_mode',mode='earn',expected='0')
        quote=self.quote()
        plan=quote['terms']['trade']
        self.assertEqual((plan['quantity'],plan['price'],plan['levels']),('0.0501','1998',2))
        self.assertEqual(self.principal('ETH'),150)
        result=self.post(quote)
        trade=result['trade']
        self.assertEqual(trade['fills'],2)
        self.assertEqual(trade['cash'],'100.1798')
        self.assertEqual(trade['fee'],'0.1001798')
        self.assertEqual(self.principal('ETH'),0)
        self.assertEqual(self.wallet(self.owner,'margin:ETH','ETH'),D('0.0999'))
        self.assertEqual(self.wallet(self.owner,'margin:ETH'),50+D(trade['cash'])-D(trade['fee'])-D(result['legs'][0]['paid']))
        self.assertGreater(self.wallet(self.owner,asset='XLAN'),0)
        self.assertEqual(self.f.api('/margin/history?symbol=ETH',self.owner)['items'][0]['source'],'exit')
        for k in [result['id'],trade['order'],result['legs'][0]['repayment']]:
            row=self.f.api(BASE+'?reference='+k,self.owner)['items'][0]
            row.pop('seq')
            self.assertEqual(row,result)
        self.quote(want=422)
        self.audit()

    def test_close_to_quote_sweep_receipt_scope_and_support(self):
        self.long()
        self.fees()
        self.bids()
        self.collateral('BTC',50)
        self.loan(symbol='BTC',quantity=30)
        result=self.post(self.quote(mode='close',settle='USDT',sweep=True))
        self.assertEqual(result['trade']['quantity'],'0.15')
        self.assertEqual(result['trade']['cash'],'299.78')
        amount=D(result['legs'][0]['transferred'])
        self.assertEqual(self.wallet(self.owner,'spot'),amount)
        self.assertEqual(amount,D('349.48022')-D(result['legs'][0]['paid']))
        self.assertEqual(self.wallet(self.owner,'margin:ETH'),0)
        self.assertEqual(self.wallet(self.owner,'margin:ETH','ETH'),0)
        self.assertEqual(self.principal('BTC'),30)
        self.assertEqual(self.wallet(self.owner,'margin:BTC'),80)
        self.assertEqual(self.f.api(BASE+'?symbol=BTC',self.owner)['items'],[])
        self.assertEqual(self.f.api(BASE+'?reference='+result['id'],self.book)['items'],[])
        self.f.api(BASE+'?uid='+self.uid,self.book,want=422)
        for t in (self.support,self.owner):
            self.f.api(BASE+'?scope=platform',t,want=403)
        desk=self.f.api(BASE+'?scope=platform&uid='+self.uid,self.admin)['items'][0]
        self.assertEqual(desk['id'],result['id'])
        ref={'type':'margin_exit','id':result['id']}
        self.f.cmd(self.book,'ticket',receipt=ref,body='其他人的结算',want=422)
        ticket=self.f.cmd(self.owner,'ticket',receipt=ref,body='核对平仓后的本息和转现货')['id']
        path='/tickets/'+ticket+'/messages'
        self.assertIsNone(self.f.api(path,self.support)['caseReceipt'])
        self.f.cmd(self.support,'claim_ticket',id=ticket)
        card=self.f.api(path,self.support)['caseReceipt']['current']
        self.assertEqual(card['trade'],result['trade'])
        self.assertEqual(card['legs'][0]['credit'],result['legs'][0]['credit'])
        self.assertFalse({'opening','remaining','tip','debit'} & card['legs'][0].keys())
        self.assertEqual(self.f.api('/tickets/records?type=margin_exit',self.owner)['items'][0]['key'],ref)
        self.audit()

    def test_no_book_needed_for_dual_repayment_and_replay(self):
        self.fund(400)
        self.collateral('ETH',200)
        self.credit(self.admin,1,native=True)
        self.f.cmd(self.admin,'fund_pool',asset='ETH',quantity='0.5')
        self.credit(self.owner,'.01',native=True)
        self.move(self.owner,'margin:ETH','.01','ETH')
        self.loan()
        self.loan('ETH','.02')
        q=self.quote(sweep=True)
        self.assertIsNone(q['terms']['trade'])
        key=uuid.uuid4().hex
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:
            replies=list(pool.map(lambda f:f.api('/command',self.owner,body(q),key),[self.f,peer]))
        self.assertEqual(replies[0],replies[1])
        r=replies[0]
        self.assertTrue(all(l['credit'] and l['repayment'] for l in r['legs']))
        self.assertEqual(self.principal('ETH')+self.principal('ETH','ETH'),0)
        self.assertEqual(self.wallet(self.owner,'spot','ETH'),D(r['legs'][1]['transferred']))
        self.f.stop()
        self.f.start()
        self.assertEqual(self.post(q,key),r)
        self.assertEqual(self.f.api(BASE+'/resolve',self.owner,body(q),key)['item'],r)
        self.post(q,want=422)
        self.audit()

    def test_base_settlement_and_abandoned_stale_or_changed_authorization(self):
        self.fund(500)
        self.collateral('ETH',200)
        self.loan()
        self.credit(self.book,1,native=True)
        self.move(self.book,'spot',1,'ETH')
        self.order(self.book,'sell','.2',2000)
        self.fees()
        q=self.quote(mode='close',settle='ETH')
        self.assertEqual(q['terms']['trade']['side'],'buy')
        self.post(q,want=422,token=self.book)
        changed={**q,'terms':{**q['terms'],'request':{**q['terms']['request'],'sweep':True}}}
        self.post(changed,want=422)
        key=uuid.uuid4().hex
        self.assertEqual(self.f.api(BASE+'/resolve',self.owner,body(q),key)['status'],'abandoned')
        self.post(q,key,want=409)
        self.collateral('ETH',1)
        self.move(self.owner,'funding',1,source='margin:ETH')
        self.post(q,want=422)
        self.assertEqual(self.principal('ETH'),150)
        q=self.quote(mode='close',settle='ETH')
        amount=D(q['terms']['trade']['quantity'])
        self.assertLessEqual(amount,D('.1'))
        self.assertGreaterEqual(amount,D('.0999'))
        result=self.post(q)
        self.assertEqual(self.principal('ETH'),0)
        self.assertEqual(self.wallet(self.owner,'margin:ETH','ETH'),amount*D('.999'))
        self.assertLess(self.wallet(self.owner,'margin:ETH'),D('.21'))
        self.assertEqual(result['trade']['feeAsset'],'ETH')
        self.audit()

    def test_real_short_buyback_all_native_pairs_separate_wallets(self):
        for sym,qty,price in [('BTC','.001',60000),('BNB','.15',400),('SOL','.6',100)]:
            self.collateral(sym,200)
            self.fund(qty,sym)
            self.base_deposit(self.book,sym,qty)
            self.move(self.book,'spot',qty,sym)
            self.loan(sym,qty,sym)
            self.order(self.book,'buy',qty,price,sym=sym)
            self.order(self.owner,'sell',qty,price,sym=sym,wallet='margin:'+sym)
            self.fees(sym)
            self.order(self.book,'sell',D(qty)*2,price,sym=sym)
            q=self.quote(symbol=sym,mode='close',settle='USDT')
            self.assertEqual(q['terms']['trade']['side'],'buy')
            self.assertGreater(D(q['terms']['trade']['quantity']),D(qty))
            result=self.post(q)
            self.assertEqual(self.principal(sym,sym),0)
            self.assertEqual(self.wallet(self.owner,'margin:'+sym,sym),D(result['legs'][1]['remaining']))
        first=self.f.api(BASE+'?limit=2',self.owner)
        second=self.f.api(BASE+'?limit=2&before='+first['next'],self.owner)
        self.assertEqual([x['symbol'] for x in first['items']+second['items']],['SOL','BNB','BTC'])
        self.audit(3)

    def test_empty_book_self_only_and_interrupted_fill_restore_original_order(self):
        self.long()
        self.quote(want=422)
        self.move(self.owner,'spot',300)
        own=self.order(self.owner,'buy','.1',2001)['id']
        self.quote(want=422)
        first,other=self.bids()
        q=self.quote(mode='close',settle='USDT',sweep=True)
        self.f.cmd(self.book,'cancel_order',id=other)
        self.post(q,want=422)
        self.assertEqual(self.sql('SELECT remaining FROM orders WHERE id=?',(first,)),[(4000000,)])
        self.order(self.book,'buy','.2',1998)
        q=self.quote(mode='close',settle='USDT',sweep=True)
        self.sql("""CREATE TRIGGER stop_sweep BEFORE INSERT ON movements WHEN NEW.reason='逐仓结算转入'
                  BEGIN SELECT RAISE(ABORT,'simulate failed last leg'); END""")
        nonce=uuid.uuid4().hex
        self.post(q,nonce,want=500)
        self.assertEqual(self.principal('ETH'),150)
        self.assertEqual(self.wallet(self.owner,'margin:ETH','ETH'),D('.15'))
        self.assertEqual(self.sql('SELECT COUNT(*) FROM margin_exits'),[(0,)])
        self.assertEqual(self.sql('SELECT remaining FROM orders WHERE id=?',(first,)),[(4000000,)])
        self.sql('DROP TRIGGER stop_sweep')
        self.post(q,nonce)
        self.assertEqual(self.sql("SELECT state FROM orders WHERE id=?",(own,)),[('open',)])
        self.audit()

    def test_fees_freeze_open_orders_and_price_protection(self):
        self.long()
        self.order(self.book,'buy','.25',1950)
        self.quote(want=422)
        q=self.quote(bandBps=300)
        self.fees()
        self.post(q,want=422)
        q=self.quote(bandBps=300)
        pending=self.order(self.owner,'sell','.01',2100,wallet='margin:ETH')['id']
        self.quote(want=422)
        self.post(q,want=422)
        self.f.cmd(self.owner,'cancel_order',id=pending)
        self.post(q,want=422)
        q=self.quote(bandBps=300)
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=True,reason='冻结测试')
        self.post(q,want=403)
        self.quote(want=403)
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=False,reason='解冻测试')
        self.assertEqual(self.principal('ETH'),150)
        self.audit(0)

    def test_replaced_bids_must_match_total_and_respect_both_edges(self):
        self.long()
        first,rest=self.bids()
        q=self.quote(mode='close',settle='USDT',sweep=True)
        self.f.cmd(self.book,'cancel_order',id=first)
        # Enough quantity at the worst tick, but the aggregate is worse.
        self.post(q,want=422)
        self.assertEqual(self.sql('SELECT remaining FROM orders WHERE id=?',(rest,)),[(20000000,)])
        self.assertEqual(self.principal('ETH'),150)
        outside=self.order(self.book,'buy','.15','2020.01')['id']
        edge=self.order(self.book,'buy','.15','2020')['id']
        r=self.post(q)
        self.assertEqual(r['trade']['cash'],'303')
        self.assertEqual(self.sql('SELECT state FROM orders WHERE id=?',(edge,)),[('filled',)])
        self.assertEqual(self.sql('SELECT remaining FROM orders WHERE id=?',(outside,)),[(15000000,)])
        self.audit()

    def test_close_to_base_requotes_material_savings_and_skips_lower_outlier(self):
        self.collateral('ETH',600)
        self.fund(500)
        self.loan()
        self.credit(self.book,2,native=True)
        self.move(self.book,'spot',2,'ETH')
        self.order(self.book,'sell','.4',2000)
        q=self.quote(mode='close',settle='ETH')
        edge=self.order(self.book,'sell','.4',1980)['id']
        outside=self.order(self.book,'sell','.4','1979.99')['id']
        # The signed quantity would leave more than one minimum-sized order.
        self.post(q,want=422)
        self.assertEqual(self.principal('ETH'),150)
        self.assertEqual(self.sql('SELECT remaining FROM orders WHERE id=?',(edge,)),[(40000000,)])
        q=self.quote(mode='close',settle='ETH')
        self.assertEqual(q['terms']['trade']['best'],'1980')
        r=self.post(q)
        self.assertEqual(D(r['trade']['cash']),D(r['trade']['quantity'])*1980)
        self.assertEqual(self.sql('SELECT remaining FROM orders WHERE id=?',(outside,)),[(40000000,)])
        self.assertLess(self.wallet(self.owner,'margin:ETH'),D('.21'))
        self.assertEqual(self.principal('ETH'),0)
        self.audit()

    def test_immutable_evidence_and_damaged_offline_audit(self):
        self.long()
        self.bids()
        self.post(self.quote(mode='close',settle='USDT',sweep=True))
        self.audit()
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql('UPDATE margin_exits SET created_ms=1')
        for i,statement in enumerate([
            "UPDATE margin_exits SET receipt=json_set(receipt,'$.legs[0].interest','0.2')",
            "UPDATE fills SET price=price+1000000 WHERE sell IN (SELECT order_id FROM margin_exits)",
            "UPDATE movements SET ref='wrong' WHERE reason='逐仓结算转入'",
            "UPDATE margin_loan_events SET source='manual' WHERE source='exit'",
            "DROP TABLE margin_exits"
        ]):
            path=self.f.path/f'damaged-exit-{i}.sqlite3'
            with closing(sqlite3.connect(self.f.db)) as src, closing(sqlite3.connect(path)) as db,db:
                src.backup(db)
                db.execute('DROP TRIGGER margin_exit_lock')
                if i==1:
                    with self.assertRaises(sqlite3.IntegrityError):
                        db.execute(statement)
                    db.execute('DROP TRIGGER spot_delivery_fixed_fill')
                db.execute(statement)
            command(self.f,'audit-wallets',db=path,ok=False)
