"""Unit-of-account, settlement, risk and restart tests through authenticated Rust HTTP routes."""
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from fixture import Instance
from interest_time import shift_loan
from test_platform import PlatformCase

WALLET = 'margin:ETH'
S = 10**8


class IsolatedCredit(PlatformCase):
    def setUp(self):
        self.traders = []
        self.credit(self.admin, 3, native=True)
        self.credit(self.admin, 2500)
        for asset, quantity in [('ETH', '3'), ('USDT', '2500')]:
            self.f.cmd(self.admin, 'fund_pool', asset=asset, quantity=quantity)

    def trader(self, cash=0, eth=0, wallet=WALLET):
        token, uid, _ = self.user('credit')
        for asset, amount in [('USDT', cash), ('ETH', eth)]:
            if amount:
                self.credit(token, amount, native=(asset == 'ETH'))
                self.move(token, wallet, amount, asset)
        self.traders.append(token)
        return token, uid

    def account(self, token):
        return self.me(token)['marginAccount']

    def history(self, token):
        return self.f.api('/margin/history', token)['items']

    def trade(self, token, side, q, price=2000, effect='MARGIN_BUY', **options):
        return self.order(token, side, q, price, wallet='margin', sideEffectType=effect, **options)

    def cancel(self, token, oid):
        return self.f.cmd(token, 'cancel_order', id=oid)

    def tearDown(self):
        self.f.prices['ETH'] = 2000
        self.f.mark_times.pop('ETH', None)
        for token in self.traders:
            for r in self.me(token)['orders']:
                if r['state'] == 'open':
                    self.cancel(token, r['id'])
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('PRAGMA foreign_key_check').fetchall(), [])
            self.assertEqual(db.execute("""SELECT 1 FROM loans l WHERE l.principal <>
                (SELECT COALESCE(SUM(open_principal),0) FROM margin_loan_events e WHERE e.uid=l.uid AND e.symbol=l.symbol AND e.asset=l.asset)""").fetchall(), [])
            self.assertEqual(db.execute('SELECT 1 FROM orders WHERE borrow_reserve<0 OR borrow_reserve>reserve OR (state<>\'open\' AND borrow_reserve<>0)').fetchall(), [])
        super().tearDown()

    def test_manual_base_and_quote_interest_priority_stale_mark_and_privacy(self):
        token, uid = self.trader(500, '.01')
        other, _ = self.trader()
        account = self.account(token)
        self.assertEqual(account['assets']['ETH']['maxBorrow'], '0.52')
        self.f.cmd(token, 'borrow', symbol='ETH', asset='ETH', quantity='0.52000001', want=422)
        nonce = uuid.uuid4().hex
        def borrow():
            return self.f.cmd(token, 'borrow', symbol='ETH', asset='ETH', quantity='.25', nonce=nonce)
        with ThreadPoolExecutor(4) as exe:
            receipts = list(exe.map(lambda _:borrow(), range(4)))
        self.assertEqual(len({r['id'] for r in receipts}), 1)
        self.f.cmd(token, 'borrow', symbol='ETH', quantity='200')
        self.move(token,'funding',400,'USDT',source=WALLET,want=422)
        self.f.cmd(token, 'fund_pool', asset='ETH', quantity='.01', want=403)
        self.f.cmd(token, 'borrow', symbol='ETH', asset='BTC', quantity='.01', want=422)
        shift_loan(self.f, uid, 365*86400, asset="ETH")
        self.assertEqual(self.account(token)['assets']['ETH']['interest'], '0.015')
        admin_loan=next(r for r in self.f.api('/staff/loans',self.admin) if r['uid']==uid and r['asset']=='ETH')
        self.assertEqual((admin_loan['interest'],admin_loan['owed']),('0.015','0.265'))
        self.f.cmd(token,'repay',symbol='ETH',asset='ETH',quantity='.01')
        rec=self.history(token)[0]
        self.assertEqual((rec['principal'],rec['interest'],rec['principalAfter']),('0','0.01','0.25'))
        self.f.mark_times['ETH'] = 1
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("DELETE FROM spot_reference_samples WHERE symbol='ETH'")
        self.assertFalse(self.account(token)['fresh'])
        self.assertEqual(self.account(token)['assets']['ETH']['maxBorrow'],'0')
        self.f.cmd(token,'borrow',symbol='ETH',asset='ETH',quantity='.01',want=503)
        self.f.cmd(token,'repay',symbol='ETH',asset='USDT',repayAll=True)
        self.f.cmd(token,'repay',symbol='ETH',asset='ETH',repayAll=True,want=422)
        self.credit(token,'.02',native=True);self.move(token,WALLET,'.02','ETH')
        self.f.cmd(token,'repay',symbol='ETH',asset='ETH',repayAll=True)
        self.assertEqual(self.account(token)['status'],'clear')
        self.assertEqual(self.history(other),[])
        one=self.f.api('/margin/history?limit=1',token)
        two=self.f.api('/margin/history?limit=1&before='+one['next'],token)
        self.assertNotEqual(one['items'][0]['id'],two['items'][0]['id'])
        self.f.api('/margin/history?limit=101',token,want=422)
        self.f.api('/staff/loan_events',self.support,want=403)
        self.assertTrue(any(r['uid']==uid and r['asset']=='ETH' for r in self.f.api('/staff/loan_events',self.admin)))
        self.f.mark_times.pop('ETH')
        self.wait_for(lambda:self.account(token)['fresh'])

    def test_short_partial_fill_returns_unused_borrow_and_buyback_repays_as_maker(self):
        seller,_=self.trader(1200,'.1')
        bid,_=self.trader(600,0,'spot')
        ask,_=self.trader(0,'.5','spot')
        oid=self.trade(seller,'sell','.5')['id']
        self.assertEqual(self.account(seller)['assets']['ETH']['principal'],'0.4')
        self.order(bid,'buy','.2',2000)
        self.cancel(seller,oid)
        self.assertEqual(self.account(seller)['assets']['ETH']['principal'],'0.1')
        self.assertEqual(self.history(seller)[0]['order'],oid)
        closing_order=self.trade(seller,'buy','.1001',1950,effect='AUTO_REPAY')['id']
        self.order(ask,'sell','.1001',1950)
        self.assertEqual(self.account(seller)['assets']['ETH']['owed'],'0')
        rec=self.history(seller)[0]
        self.assertEqual((rec['order'],rec['asset'],rec['source']),(closing_order,'ETH','fill'))
        self.assertEqual(self.wallet(seller,WALLET,'USDT'),Decimal('1404.805'))
        self.assertGreater(self.wallet(seller,WALLET,'ETH'),0)

    def test_price_improvement_expiration_opt_out_and_atomic_failures(self):
        buyer,_=self.trader(0,1)
        seller,_=self.trader(0,'.3','spot')
        self.order(seller,'sell','.1',1900)
        r=self.trade(buyer,'buy','.2',2000,timeInForce='IOC')
        self.assertEqual((r['filled'],r['state']),('0.1','expired'))
        hist=self.history(buyer)
        self.assertEqual(hist[0]['source'],'expiry')
        # Price improvements first fund the remaining order, then repay the excess.
        self.assertAlmostEqual(Decimal(self.account(buyer)['assets']['USDT']['owed']),Decimal(190),places=4)
        self.assertEqual({e['source'] for e in hist},{'order','price_improvement','expiry'})
        kept=self.trade(buyer,'buy','.05',1800,autoRepayAtCancel=False)
        self.cancel(buyer,kept['id'])
        self.assertEqual(self.wallet(buyer,WALLET,'USDT'),90)
        before=[e['id'] for e in self.history(buyer)]
        self.trade(buyer,'buy','.2',2000,kind='market',want=422)
        self.assertEqual([e['id'] for e in self.history(buyer)],before)
        self.order(seller,'sell','.05',1900)
        self.trade(buyer,'buy','.2',2000,kind='limit_maker',want=422)
        self.assertEqual([e['id'] for e in self.history(buyer)],before)
        self.order(buyer,'buy','.01',2000,wallet='spot',sideEffectType='AUTO_REPAY',want=422)
        self.trade(buyer,'buy','.01',2000,autoRepayAtCancel='false',want=422)

    def test_fok_rolls_back_ineligible_depth_and_no_unrelated_debt_repayment(self):
        user,_=self.trader(1500,'.2')
        other,_=self.trader(0,'.1','spot')
        self.trade(user,'sell','.2',2000,effect='NO_SIDE_EFFECT')
        self.order(other,'sell','.1',1900)
        before=self.wallet(other,'spot','ETH','held')
        full=self.trade(user,'buy','.25',2000,timeInForce='FOK')
        self.assertEqual((full['filled'],full['state']),('0','expired'))
        self.assertEqual(self.wallet(other,'spot','ETH','held'),before)
        user2,_=self.trader(1000)
        oid=self.trade(user2,'sell','.25',2150)['id']
        self.credit(user2,'.3',native=True);self.move(user2,WALLET,'.3','ETH')
        self.f.cmd(user2,'repay',symbol='ETH',asset='ETH',repayAll=True)
        self.f.cmd(user2,'borrow',symbol='ETH',asset='ETH',quantity='.2')
        self.cancel(user2,oid)
        self.assertEqual(self.account(user2)['assets']['ETH']['principal'],'0.2')

    def test_confirmation_borrow_ceiling_and_replacement_rollback(self):
        user,_=self.trader(900,'.05')
        before=self.account(user)
        self.move(user,'funding','.01','ETH',source=WALLET)
        self.trade(user,'sell','.1',2100,maxBorrow='.05',want=422)
        self.assertEqual(self.history(user),[])
        self.assertEqual(self.account(user)['assets']['ETH']['pool'],before['assets']['ETH']['pool'])
        oid=self.trade(user,'sell','.1',2100,maxBorrow='.06')['id']
        r=next(o for o in self.me(user)['orders'] if o['id']==oid)
        expected={'revision':r['edit_revision'],'price':r['price'],'quantity':r['quantity'],'remaining':r['remaining']}
        self.f.cmd(user,'amend_order',id=oid,venue='spot',symbol='ETH',wallet=WALLET,remaining='.15',
                   price='2150',expected=expected,maxBorrow='.10',want=422)
        self.assertEqual(len(self.history(user)),1)
        self.assertEqual(next(o for o in self.me(user)['orders'] if o['id']==oid)['state'],'open')
        self.trade(user,'buy','.01',2000,effect='AUTO_REPAY',maxBorrow='0',want=422)
        self.assertEqual(self.trade(user,'buy','.01',1800,maxBorrow='0')['state'],'open')

    def test_amend_retains_effect_and_releases_only_unused_principal(self):
        token,_=self.trader(1200,'.1')
        oid=self.trade(token,'sell','.5',2150,effect='AUTO_BORROW_REPAY')['id']
        def amend(q,p):
            r=next(o for o in self.me(token)['orders'] if o['id']==oid)
            return self.f.cmd(token,'amend_order',id=oid,venue='spot',symbol='ETH',wallet=WALLET,
                remaining=q,price=p,expected={'revision':r['edit_revision'],'price':r['price'],'quantity':r['quantity'],'remaining':r['remaining']})
        amend('.3','2150')
        self.assertEqual(self.account(token)['assets']['ETH']['principal'],'0.3')
        # Only 0.1 of the 0.2 release was loan-sourced.
        self.assertEqual(self.history(token)[0]['amount'],'0.1')
        amend('.35','2100')
        open_orders=[o for o in self.me(token)['orders'] if o['state']=='open']
        self.assertEqual(len(open_orders),1)
        self.assertNotEqual(open_orders[0]['id'],oid)
        self.assertEqual(open_orders[0]['margin_effect'],'AUTO_BORROW_REPAY')
        self.assertEqual(open_orders[0]['borrow_reserve'],'0.25')
        self.cancel(token,open_orders[0]['id'])
        self.assertEqual(self.account(token)['assets']['ETH']['owed'],'0')

    def test_short_liquidation_waits_for_real_asks_and_keeps_other_wallets(self):
        user,_=self.trader(1000)
        bid,_=self.trader(2000,0,'spot')
        ask,_=self.trader(0,1,'spot')
        self.order(bid,'buy','.5',2000)
        self.trade(user,'sell','.5',2000,kind='market')
        self.credit(user,30);self.move(user,'spot',30)
        unrelated=self.order(user,'buy','.01',1500)['id']
        self.f.prices['ETH']=3800
        self.wait_for(lambda:self.account(user)['status']=='liquidating')
        self.assertGreaterEqual(Decimal(self.account(user)['assets']['ETH']['owed']),Decimal('.5'))
        self.assertEqual(self.wallet(user,WALLET),2000)
        # Worsening price keeps this account below the threshold after the first partial buyback.
        self.f.prices['ETH']=4100
        self.wait_for(lambda:self.account(user)['markPrice']=='4100')
        self.order(ask,'sell','.2',4050)
        self.wait_for(lambda:self.wallet(ask,'spot','USDT')==810,25)
        self.assertAlmostEqual(Decimal(self.account(user)['assets']['ETH']['principal']),Decimal('.3'),places=6)
        self.assertEqual(self.wallet(user,WALLET),1190)
        self.assertTrue(any(r['id']==unrelated and r['state']=='open' for r in self.me(user)['orders']))
        self.assertEqual(self.history(user)[0]['source'],'liquidation')
        self.f.prices['ETH']=2000
        self.wait_for(lambda:self.account(user)['markPrice']=='2000')

    def test_forced_trade_stops_when_same_coin_cash_restores_coverage(self):
        user,_=self.trader(80,'.05')
        bidder,_=self.trader(100,0,'spot')
        self.f.cmd(user,'borrow',symbol='ETH',asset='USDT',quantity='100')
        self.move(user,'funding',100,source=WALLET)
        self.order(bidder,'buy','.05',575)
        self.f.prices['ETH']=575
        self.wait_for(lambda:self.wallet(user,WALLET)==0,25)
        account=self.account(user)
        self.assertEqual(account['status'],'warning')
        self.assertEqual(account['assets']['ETH']['free'],'0.05')
        self.assertAlmostEqual(Decimal(account['assets']['USDT']['owed']),Decimal(20),places=4)
        self.assertEqual(self.wallet(bidder,'spot','ETH'),0)
        self.assertEqual([r['source'] for r in self.history(user)],['liquidation','manual'])
        self.f.prices['ETH']=2000
        self.wait_for(lambda:self.account(user)['markPrice']=='2000')

    def test_legacy_quote_loan_migrates_once_with_fractional_carry(self):
        with Instance() as temp:
            case=PlatformCase();case.f=temp
            token,uid,_=case.user('legacycredit')
            temp.stop()
            at=int(time.time())-2
            with closing(sqlite3.connect(temp.db)) as db,db:
                db.executescript('DROP TABLE IF EXISTS margin_interest_clocks; DROP TABLE IF EXISTS margin_clock_origin; DROP TABLE margin_loan_events; DROP TABLE loans; CREATE TABLE loans(uid TEXT REFERENCES users,symbol TEXT,principal INTEGER,interest INTEGER,updated INTEGER,carry INTEGER,PRIMARY KEY(uid,symbol));')
                db.execute('INSERT INTO loans VALUES(?,?,?,?,?,?)',(uid,'ETH',1,2,at,345))
            for _ in range(2):
                temp.start()
                r=temp.api('/margin/history',token)
                self.assertEqual(len(r['items']),1)
                detail=temp.api('/margin/interest?symbol=ETH&asset=USDT',token)
                opening=detail['summary']
                self.assertEqual((opening['opening'],opening['due'],opening['paid'],opening['accrued']),('0.00000002','0.00000002','0','0'))
                event=detail['items'][0]
                self.assertEqual((event['state'],event['after'],event['paid'],event['movement']),('opening','0.00000002','0',None))
                self.assertEqual((r['items'][0]['asset'],r['items'][0]['amount'],r['items'][0]['source']),('USDT','0.00000003','migration'))
                with closing(sqlite3.connect(temp.db)) as db:
                    self.assertEqual(db.execute('SELECT asset,principal,interest,updated,carry FROM loans').fetchall(),[('USDT',1,2,at,345)])
                temp.stop()
