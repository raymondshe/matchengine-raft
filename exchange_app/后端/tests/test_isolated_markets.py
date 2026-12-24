"""Exercise each isolated wallet through the authenticated exchange, including shared-pool contention."""
import json
import sqlite3
import subprocess
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier

from fixture import BIN, Instance
from native_fixture import NativeFixture
from test_c2c_incoming import second_service
from test_platform import PlatformCase
from test_spot_conditions import leg


class IsolatedMarketCase(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.node = NativeFixture(self.f)
        self.addCleanup(self.node.close)
        self.admin = self.f.api('/login', data=self.f.staff['平台管理员'])['token']
        self.support = self.f.api('/login', data=self.f.staff['客服坐席'])['token']
        self.owner, self.uid, _ = self.user('isolated-owner')
        self.book, self.bid, _ = self.user('maker')
        self.credit(self.owner, 1200)
        self.credit(self.book, 5000)
        self.move(self.book, 'spot', 5000)

    def collateral(self, symbol, amount):
        return self.move(self.owner, 'margin:' + symbol, amount)

    def base_deposit(self, token, symbol, quantity):
        network, decimals = {'BTC': ('BTC', 8), 'BNB': ('BSC', 18), 'SOL': ('SOL', 9)}[symbol]
        address = self.node.assign(self, token, network, self.me(token)['user']['id'])
        raw = int(Decimal(str(quantity)) * 10**decimals)
        txid = self.node.create(network, address, raw, auto=False)
        if network == 'BTC':
            self.node.heights[network] += 5
        self.assertEqual(Decimal(self.f.verify(token, network, txid)['amount']), Decimal(str(quantity)))

    def fund(self, amount, coin='USDT'):
        if coin == 'USDT':
            self.credit(self.admin, amount)
        else:
            self.base_deposit(self.admin, coin, amount)
        self.f.cmd(self.admin, 'fund_pool', quantity=str(amount), asset=coin)

    def principal(self, symbol, coin='USDT'):
        return Decimal(self.me(self.owner)['marginAccounts'][symbol]['assets'][coin]['principal'])

    def reconciliation(self):
        return self.f.api('/margin/reconciliation', self.admin)

    def tearDown(self):
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('PRAGMA foreign_key_check').fetchall(), [])
        report = self.reconciliation()
        self.assertEqual(report['issues'], [], report)
        self.assertEqual(report['mismatches'], 0, report)
        self.assertEqual(len(report['markets']), 8)
        super().tearDown()


class IsolatedMarkets(IsolatedMarketCase):
    def test_independent_quote_debt_limits_history_and_restart(self):
        self.fund(1500)
        for symbol, cash in [('BTC',100),('SOL',300),('BNB',1)]:
            self.collateral(symbol, cash)
        self.f.cmd(self.owner,'borrow',symbol='BTC',quantity='120')
        self.f.cmd(self.owner,'borrow',symbol='SOL',quantity='350')
        self.f.cmd(self.owner,'borrow',symbol='BNB',quantity='3',want=422)
        self.f.cmd(self.owner,'borrow',symbol='BTC',asset='SOL',quantity='1',want=422)
        self.f.cmd(self.owner,'repay',symbol='ETH',quantity='30',want=422)
        self.f.cmd(self.owner,'repay',symbol='SOL',quantity='100')
        self.assertEqual(self.principal('BTC'), 120)
        self.assertGreaterEqual(self.principal('SOL'), 250)
        self.move(self.owner,'margin:SOL','200',source='margin:BTC',want=422)
        self.move(self.owner,'margin:SOL','20',source='margin:BTC')
        self.assertEqual(self.wallet(self.owner,'margin:BTC'),200)
        self.f.cmd(self.owner,'borrow',symbol='BTC',quantity='10')
        all_loans=self.me(self.owner)
        self.assertEqual(all_loans['marginAccount'],all_loans['marginAccounts']['ETH'])
        self.assertEqual(set(all_loans['marginAccounts']),{'ETH','BTC','BNB','SOL'})
        for sym, acct in all_loans['marginAccounts'].items():
            self.assertEqual(set(acct['assets']),{sym,'USDT'})
            self.assertEqual(acct['symbol'],sym)
        self.f.stop()
        self.f.start()
        first = self.f.api('/margin/history?symbol=BTC&limit=1',self.owner)
        second = self.f.api('/margin/history?symbol=BTC&before='+first['next'],self.owner)
        self.assertEqual([r['amount'] for r in first['items']+second['items']],['10','120'])
        self.f.api('/margin/history?symbol=SOL&before='+first['next'],self.owner,want=422)
        self.f.api('/margin/history?symbol=BTC&before='+first['next'],self.book,want=422)
        self.assertEqual(self.f.api('/margin/history?symbol=SOL',self.book)['items'],[])
        self.f.cmd(self.owner,'repay',symbol='BTC',repayAll=True)
        self.assertEqual(self.principal('BTC'),0)
        self.assertGreaterEqual(self.principal('SOL'),250)
        self.f.api('/margin/reconciliation',self.owner,want=403)
        self.f.api('/margin/reconciliation',self.support,want=403)
        self.f.api('/margin/reconciliation',self.admin,device='a'*64,want=401)
        self.assertEqual(next(r for r in self.reconciliation()['markets'] if r['symbol']=='SOL' and r['asset']=='USDT')['accounts'],1)

    def test_two_services_share_finite_pool_and_nonce(self):
        self.fund(100)
        for sym in ('BTC','SOL'): self.collateral(sym,150)
        barrier = Barrier(4)
        with second_service(self.f) as peer:
            nonces = {sym:uuid.uuid4().hex for sym in ('BTC','SOL')}
            def borrow(job):
                service,sym=job
                barrier.wait()
                return sym,service.cmd(self.owner,'borrow',symbol=sym,quantity='100',nonce=nonces[sym],want=(200,422))
            with ThreadPoolExecutor(4) as workers:
                replies=list(workers.map(borrow,[(s,sym) for s in (self.f,peer) for sym in ('BTC','SOL')]))
        winners=[(sym,r['id']) for sym,r in replies if 'id' in r]
        self.assertEqual(len(winners),2)
        self.assertEqual(len(set(winners)),1)
        winning=winners[0][0]
        losing=next(sym for sym in nonces if sym!=winning)
        self.assertEqual(self.principal(winning),100)
        self.assertEqual(self.principal(losing),0)
        self.assertEqual(self.wallet(self.owner,'margin:'+losing),150)
        self.assertEqual(self.me(self.owner)['marginAccounts'][losing]['assets']['USDT']['pool'],'0')

    def test_each_native_short_partially_matches_then_repays_only_own_order_and_chart(self):
        for sym, quantity, half, price in [('BTC','.002','.001',60000),('BNB','.4','.2',400),('SOL','1','.5',100)]:
            with self.subTest(symbol=sym):
                q,part = Decimal(quantity),Decimal(half)
                wallet='margin:'+sym
                self.collateral(sym,300)
                self.fund(str(q*2),sym)
                self.base_deposit(self.book,sym,q)
                self.move(self.book,'spot',q,sym)
                self.order(self.owner,'sell',q,price,sym=sym,wallet='margin:ETH',want=422)
                order=self.order(self.owner,'sell',q,price,sym=sym,wallet=wallet,sideEffectType='MARGIN_BUY')
                self.assertEqual(self.principal(sym,sym),q)
                self.order(self.book,'buy',part,price,sym=sym)
                self.f.cmd(self.owner,'cancel_order',id=order['id'])
                self.assertEqual(self.principal(sym,sym),part)
                step = Decimal('.00001') if sym=='BTC' else Decimal('.001')
                close=self.order(self.owner,'buy',part+step,price-1,sym=sym,wallet=wallet,sideEffectType='AUTO_REPAY')
                filled=self.order(self.book,'sell',part+step,price-1,sym=sym)
                self.assertEqual(filled['state'],'filled')
                self.assertEqual(self.principal(sym,sym),0)
                rows=self.f.api('/margin/history?symbol='+sym,self.owner)['items']
                self.assertEqual([r['source'] for r in rows],['fill','cancel','order'])
                self.assertEqual(rows[0]['order'],close['id'])
                self.assertTrue(all(r['symbol']==sym and r['asset']==sym for r in rows))
                with closing(sqlite3.connect(self.f.db)) as db:
                    stamp=db.execute('SELECT created FROM fills WHERE buy=?',(close['id'],)).fetchone()[0]
                body=dict(source='venue-spot',symbol=sym+'USDT',interval='1m',account='margin',times=[stamp//60*60000])
                marker=self.f.api('/klines/mine',self.owner,body)['markers'][0]
                self.assertEqual(marker['buy']['baseVolume'],str(part+step))
                self.assertEqual(self.f.api('/klines/mine',self.owner,{**body,'account':'spot'})['markers'],[])

    def test_sol_conditional_list_borrows_on_activation_and_pairs_stay_separate(self):
        self.fund(600)
        self.fund(2,'SOL')
        self.collateral('BTC',200)
        self.collateral('SOL',300)
        self.f.cmd(self.owner,'borrow',symbol='BTC',quantity='80')
        self.base_deposit(self.book,'SOL',2)
        self.move(self.book,'spot',2,'SOL')
        working=self.f.cmd(self.owner,'spot_order_list',symbol='SOL',venue='spot',wallet='margin',side='buy',type='limit',
            price='98',quantity='.5',followUp=dict(sizing='fixed',quantity='1',takeProfit=leg('maker',110),
            stopLoss=leg('limit',85,90),sideEffectType='AUTO_BORROW_REPAY',maxBorrow='.51'))
        self.assertEqual(self.principal('SOL','SOL'),0)
        self.order(self.book,'sell','.5',98,sym='SOL')
        pair=self.f.api('/spot/order-lists?id='+working['id'],self.owner)['items'][0]
        self.assertEqual(pair['state'],'armed',pair)
        loan=self.principal('SOL','SOL')
        self.assertGreaterEqual(loan,Decimal('.5'))
        plan=pair['plan']
        events=self.f.api('/margin/history?plan='+plan+'&symbol=SOL',self.owner)
        self.assertEqual(events['items'][0]['symbol'],'SOL')
        self.f.api('/margin/history?plan='+plan+'&symbol=BTC',self.owner,want=422)
        self.f.cmd(self.owner,'cancel_spot_list',id=working['id'],expected='armed',expectedPlan=plan)
        self.assertEqual(self.principal('SOL','SOL'),0)
        self.assertEqual(self.principal('BTC'),80)
        self.assertEqual(self.f.api('/margin/conditions/audit',self.admin)['mismatches'],0)
        self.f.cli('audit-spot-lists')

    def test_sol_liquidation_requires_real_bid_and_preserves_btc_orders_and_debt(self):
        self.fund(2000)
        self.base_deposit(self.owner,'SOL',10)
        self.move(self.owner,'margin:SOL',10,'SOL')
        self.collateral('BTC',300)
        self.f.cmd(self.owner,'borrow',symbol='BTC',quantity='60')
        keep=self.order(self.owner,'buy','.001',56000,sym='BTC',wallet='margin')
        self.f.cmd(self.owner,'borrow',symbol='SOL',quantity='500')
        self.move(self.owner,'funding',500,source='margin:SOL')
        # Missing marks in another leveraged market must not block the scanner.
        self.f.mark_times['BTC']=1
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DELETE FROM spot_reference_samples WHERE symbol='BTC'")
        self.assertFalse(self.me(self.owner)['marginAccounts']['BTC']['fresh'])
        self.f.prices['SOL']=53
        self.wait_for(lambda:self.me(self.owner)['marginAccounts']['SOL']['status']=='liquidating')
        self.assertEqual(self.principal('SOL'),500)
        self.assertEqual(self.wallet(self.book,'spot','SOL'),0)
        self.order(self.book,'buy','10','53',sym='SOL')
        self.wait_for(lambda:self.principal('SOL')==0,32)
        self.assertGreater(self.wallet(self.book,'spot','SOL'),0)
        self.assertGreater(self.wallet(self.owner,'margin:SOL'),0)
        self.assertEqual(self.principal('BTC'),60)
        self.assertEqual(self.wallet(self.owner,'margin:BTC','USDT','held'),56)
        self.assertTrue(any(o['id']==keep['id'] and o['state']=='open' for o in self.me(self.owner)['orders']))
        self.assertEqual(self.f.api('/margin/history?symbol=SOL',self.owner)['items'][0]['source'],'liquidation')

    def test_short_liquidation_uses_btc_lots_and_recovers_without_spending_sol_cash(self):
        self.fund('.02','BTC')
        self.base_deposit(self.book,'BTC','.01')
        self.move(self.book,'spot','.01','BTC')
        self.collateral('BTC',400)
        self.collateral('SOL',200)
        self.f.cmd(self.owner,'borrow',symbol='BTC',asset='BTC',quantity='.003997')
        self.move(self.owner,'funding','.003997','BTC',source='margin:BTC')
        self.f.prices['BTC']=92000
        self.wait_for(lambda:self.me(self.owner)['marginAccounts']['BTC']['status']=='liquidating')
        ask=self.order(self.book,'sell','.005',92000,sym='BTC')
        self.wait_for(lambda:self.principal('BTC','BTC')<Decimal('.003997'),35)
        with closing(sqlite3.connect(self.f.db)) as db:
            fills=db.execute('SELECT quantity,price FROM fills WHERE sell=?',(ask['id'],)).fetchall()
            self.assertTrue(fills)
            self.assertTrue(all(q%1000==0 and price==92000*10**8 for q,price in fills))
        self.assertEqual(self.wallet(self.owner,'margin:SOL'),200)
        self.assertEqual(self.principal('SOL'),0)
        self.assertNotEqual(self.me(self.owner)['marginAccounts']['BTC']['status'],'liquidating')

    def test_amend_and_signed_batch_cancel_release_only_selected_market_loans(self):
        for sym,cash,amount,price in [('SOL',200,'1',100),('BNB',250,'.4',400)]:
            self.fund(amount,sym)
            self.collateral(sym,cash)
            order=self.order(self.owner,'sell',amount,price,sym=sym,wallet='margin',sideEffectType='MARGIN_BUY')
            if sym=='SOL': sol=order['id']
            else: bnb=order['id']
        detail=self.f.api('/orders/receipt?order='+sol,self.owner)['detail']
        self.f.cmd(self.owner,'amend_order',id=sol,venue='spot',wallet='margin:SOL',symbol='SOL',price='100',remaining='.4',
                   expected={k:detail[k] for k in ('revision','price','quantity','remaining')})
        self.assertEqual(self.principal('SOL','SOL'),Decimal('.4'))
        scope=dict(wallet='margin:SOL',symbol='SOL',side='sell',category='orders')
        self.f.api('/orders/cancel-all/quote',self.owner,{**scope,'symbol':'BNB'},want=422)
        check=self.f.api('/orders/cancel-all/quote',self.owner,scope)
        self.assertEqual(check['count'],1)
        args=dict(nonce=check['id'],authorization=check['authorization'])
        first=self.f.cmd(self.owner,'cancel_all_orders',**args)
        self.assertEqual(first,self.f.cmd(self.owner,'cancel_all_orders',**args))
        self.assertEqual(self.principal('SOL','SOL'),0)
        self.assertEqual(self.principal('BNB','BNB'),Decimal('.4'))
        self.assertEqual(self.f.api('/orders/receipt?order='+bnb,self.owner)['detail']['state'],'open')
        self.assertEqual(self.f.api('/orders/cancel-all/'+check['id']+'/audit',self.admin)['mismatches'],0)
        self.assertEqual([r['source'] for r in self.f.api('/margin/history?symbol=SOL',self.owner)['items']],['cancel','amend','order'])

    def test_automatic_storage_rollback_releases_writer_and_original_borrow_retries_once(self):
        self.fund(100)
        self.collateral('BTC',100)
        args=dict(symbol='BTC',asset='USDT',quantity='20',nonce=uuid.uuid4().hex)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("CREATE TRIGGER failed_receipt BEFORE INSERT ON margin_loan_events BEGIN SELECT RAISE(ROLLBACK,'fixture: storage aborted transaction'); END")
        self.f.cmd(self.owner,'borrow',**args,want=500)
        self.assertEqual(self.principal('BTC'),0)
        self.assertEqual(self.wallet(self.owner,'margin:BTC'),100)
        self.assertEqual(self.reconciliation()['events'],0)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DROP TRIGGER failed_receipt")
        first=self.f.cmd(self.owner,'borrow',**args)
        self.assertEqual(self.f.cmd(self.owner,'borrow',**args),first)
        account=self.me(self.owner)['marginAccounts']['BTC']['assets']['USDT']
        self.assertEqual((account['principal'],account['free'],account['pool']),('20','120','80'))
        self.assertEqual(self.reconciliation()['events'],1)

    def test_reconciliation_detects_wrong_wallet_and_principal_in_readonly_copy(self):
        self.fund(100)
        self.collateral('BTC',100)
        loan=self.f.cmd(self.owner,'borrow',symbol='BTC',quantity='20')
        dest=self.f.path/'audit-copy.sqlite3'
        with closing(sqlite3.connect(self.f.db)) as src,closing(sqlite3.connect(dest)) as d, d:
            src.backup(d)
            d.execute("UPDATE movements SET wallet='margin:SOL' WHERE ref=? AND uid=?",(loan['id'],self.uid))
            d.execute("UPDATE margin_loan_events SET open_principal=open_principal-1 WHERE reference=?",(loan['id'],))
        check=subprocess.run([BIN,'audit-isolated-margin'],env={**self.f.env,'EXCHANGE_DB':str(dest)},capture_output=True,text=True)
        self.assertNotEqual(check.returncode,0)
        self.assertEqual({e['check'] for e in json.loads(check.stdout)['issues']},{'loan_journal','open_principal'})
        with closing(sqlite3.connect(dest)) as db, db:
            db.execute('DROP TABLE margin_loan_events')
        check=subprocess.run([BIN,'audit-isolated-margin'],env={**self.f.env,'EXCHANGE_DB':str(dest)},capture_output=True,text=True)
        self.assertNotEqual(check.returncode,0)
        self.assertEqual(json.loads(check.stdout)['issues'][0]['check'],'missing_loan_events')
