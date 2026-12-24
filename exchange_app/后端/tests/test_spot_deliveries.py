"""Match real orders and verify the private settlement on either side against the wallet."""
import json
import subprocess
import sqlite3
import unittest
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode

from spot_delivery_fixture import before_deliveries
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service

D = Decimal
API = '/spot/settlements/'


class SpotDeliveries(ExpressCase):
    def setUp(self):
        super().setUp()
        self.b, self.buyer, self.credentials = self.user('delivery-b')
        self.s, self.seller, _ = self.user('delivery-s')
        self.credit(self.b, 1000)
        self.move(self.b, 'spot', 1000)
        self.credit(self.s, 1, native=True)
        self.move(self.s, 'spot', 1, 'ETH')

    def receipt(self, token, **query):
        want = query.pop('want', 200)
        return self.f.api(API + 'receipt?' + urlencode(query), token, want=want)

    def match(self, qty='.02', bid='2010', ask='2000'):
        seller = self.order(self.s, 'sell', qty, ask)['id']
        buyer = self.order(self.b, 'buy', qty, bid)['id']
        seq = self.f.api('/orders/receipt?order=' + buyer, self.b)['items'][0]['seq']
        return buyer, seller, seq

    def fees(self, maker, taker):
        self.f.cmd(self.admin, 'set_trade_fees', venue='spot', symbol='ETH',
                   expected='0', makerPpm=maker, takerPpm=taker)

    def totals(self):
        report = self.f.api(API + 'audit', self.admin)
        self.assertEqual(report['mismatches'], 0, report)
        self.f.cli('audit-spot-settlements')
        return report

    def test_partial_prices_zero_fee_and_cancel_release_with_separate_unique_receipts(self):
        self.order(self.s, 'sell', '.02', 1990)
        self.order(self.s, 'sell', '.03', 2000)
        oid = self.order(self.b, 'buy', '.06', 2010)['id']
        self.f.cmd(self.b, 'cancel_order', id=oid)
        fills = self.f.api('/orders/receipt?order=' + oid, self.b)['items']
        journal = self.f.api('/wallets/history', self.b)['items']
        marked = {m['seq'] for m in journal if m.get('spotDelivery')}
        seen = set()
        for f, (spent, change) in zip(fills, [('60', '.3'), ('39.8', '.4')], strict=True):
            r = self.receipt(self.b, order=oid, fill=f['seq'])
            self.assertEqual((r['owner'], r['evidence'], r['side'], r['role']), (self.buyer, 'posted', 'buy', 'taker'))
            self.assertEqual((r['incoming']['available'], r['outgoing']['spent'], D(r['outgoing']['released'])),
                             (f['quantity'], spent, D(change)))
            self.assertEqual(r['incoming']['fee'], '0')
            for m in r['movements']:
                self.assertNotIn(m['seq'], seen)
                seen.add(m['seq'])
                self.assertEqual(self.receipt(self.b, movement=m['seq']), r)
                for part in ('free', 'held'):
                    self.assertEqual(D(m['balance'][part+'Before']) + D(m[part+'Delta']), D(m['balance'][part+'After']))
        self.assertEqual(marked, seen)
        self.assertEqual(self.wallet(self.b, 'spot'), D('900.2'))
        self.assertEqual((self.wallet(self.b,'spot',field='held'),self.wallet(self.b,'spot','ETH')),(0,D('.05')))
        self.assertEqual(self.totals()['receipts'], 2)

    def test_pinned_fees_both_sides_net_zero_and_assigned_support_redaction(self):
        self.fees(500, 1000000)
        buy, sell, fill = self.match()
        br = self.receipt(self.b, order=buy, fill=fill)
        sr = self.receipt(self.s, order=sell, fill=fill)
        self.assertEqual(br['incoming'], {'asset':'ETH','gross':'0.02','fee':'0.02','net':'0','repaid':'0','available':'0'})
        self.assertEqual((sr['incoming']['fee'],sr['incoming']['available']),('0.02','39.98'))
        self.assertEqual(len(br['movements']), 3)
        self.assertNotIn(self.seller, json.dumps(br))
        self.assertNotIn(sell, json.dumps(br))
        for m in br['movements']:
            self.assertEqual(self.receipt(self.b, movement=m['seq']),br)
            self.receipt(self.s, movement=m['seq'], want=422)
        self.receipt(self.s, order=buy, fill=fill, want=422)
        self.receipt(self.support, order=buy, fill=fill, scope='platform', want=403)
        self.receipt(self.b, order=buy, fill=fill, scope='platform', want=403)
        self.assertEqual(self.receipt(self.admin, order=buy, fill=fill, scope='platform'), br)
        ticket = self.f.cmd(self.b, 'ticket', receipt={'type':'order','id':buy}, body='核对这笔实扣与到账')['id']
        self.receipt(self.support, order=buy, fill=fill, ticket=ticket, want=403)
        self.f.cmd(self.support,'claim_ticket', id=ticket)
        self.receipt(self.support, order=sell, fill=fill, ticket=ticket, want=403)
        self.assertEqual(self.f.api(API+'fills?'+urlencode(dict(order=buy,ticket=ticket)), self.support)['items'], [fill])
        card = self.receipt(self.support, order=buy, fill=fill, ticket=ticket)
        for m in card['movements']:
            self.assertNotIn('balance',m)
        self.assertEqual(card['incoming'], br['incoming'])
        self.f.cmd(self.support,'unclaim_ticket', id=ticket)
        self.receipt(self.support, order=buy, fill=fill, ticket=ticket, want=403)
        for inp in ('0','-1','01','9223372036854775808'):
            self.receipt(self.b, order=buy, fill=inp, want=422)
        self.receipt(self.b, order=buy, fill=fill, movement=br['movements'][0]['seq'], want=422)
        self.receipt('', order=buy, fill=fill, want=401)
        self.f.api(API+'audit', self.support, want=403)
        self.totals()

    def test_restart_and_concurrent_two_process_identical_authorizations(self):
        self.order(self.s,'sell','.08',2000)
        with second_service(self.f) as other, ThreadPoolExecutor(8) as workers:
            keys = [uuid.uuid4().hex for _ in range(8)]
            def take(i):
                server = other if i%2 else self.f
                return server.cmd(self.b, 'order', venue='spot',symbol='ETH',wallet='spot',side='buy',type='limit',
                                  quantity='.01',price='2010',nonce=keys[i//2])['id']
            orders = list(workers.map(take,range(16)))
            self.assertEqual(len(set(orders)),8)
            for order in set(orders):
                items=other.api('/orders/receipt?order='+order,self.b)['items']
                self.assertEqual(len(items),1)
                r=self.receipt(self.b,order=order,fill=items[0]['seq'])
                self.assertEqual((r['outgoing']['spent'],r['outgoing']['released']),('20','0.1'))
        self.f.stop()
        self.f.start()
        self.assertEqual(self.totals()['receipts'],8)
        self.f.cli('audit-wallets')

    def test_history_uses_exact_fee_journal_and_never_guesses_identical_zero_fee_trades(self):
        prior = [self.match() for _ in range(2)]
        self.fees(0,1000)
        buy,sell,fill = self.match()
        original = self.receipt(self.b,order=buy,fill=fill)
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db, db:
            before_deliveries(db)
        self.f.start()
        self.assertEqual(self.receipt(self.b,order=buy,fill=fill), dict(original,evidence='feeJournal'))
        sr=self.receipt(self.s,order=sell,fill=fill)
        self.assertEqual((sr['evidence'],sr['incoming']['fee']),('feeJournal','0'))
        for m in sr['movements']:
            self.assertEqual(self.receipt(self.s,movement=m['seq']),sr)
        for old,_,seq in prior:
            r=self.receipt(self.b,order=old,fill=seq)
            self.assertEqual((r['evidence'],r['movements']),('legacyUnlinked',[]))
            self.assertNotIn('incoming',r)
        report=self.totals()
        self.assertEqual((report['historicalVerified'],report['historicalUnlinked'],report['receipts']),(1,2,0))
        self.match()
        self.assertEqual(self.totals()['receipts'],1)

    def test_borrowed_limit_better_price_and_actual_proceeds_repayments(self):
        self.credit(self.admin,1000)
        self.f.cmd(self.admin,'fund_pool',asset='USDT',quantity='1000')
        self.credit(self.b,1,native=True)
        self.move(self.b,'margin:ETH',1,'ETH')
        self.order(self.s,'sell','.1',1900)
        buy=self.order(self.b,'buy','.2',2000,wallet='margin',sideEffectType='MARGIN_BUY',timeInForce='IOC')['id']
        first=self.f.api('/orders/receipt?order='+buy,self.b)['items'][0]['seq']
        r=self.receipt(self.b,order=buy,fill=first)
        self.assertEqual((r['outgoing']['released'],r['outgoing']['repaid'],r['outgoing']['available']),('10','10','0'))
        self.assertEqual([p['source'] for p in r['repayments']],['price_improvement'])
        sale=self.order(self.b,'sell','.05',2000,wallet='margin',sideEffectType='AUTO_REPAY')['id']
        self.credit(self.s,120)
        self.move(self.s,'spot',120)
        self.order(self.s,'buy','.05',2000)
        second=self.f.api('/orders/receipt?order='+sale,self.b)['items'][0]['seq']
        net=self.receipt(self.b,order=sale,fill=second)
        self.assertEqual((net['incoming']['gross'],net['incoming']['repaid'],net['incoming']['available']),('100','100','0'))
        for receipt in (r,net):
            p=receipt['repayments'][0]
            self.assertEqual(self.receipt(self.b,movement=p['movement']),receipt)
            self.assertEqual(D(p['amount']),D(p['principal'])+D(p['interest']))
        self.assertEqual(self.totals()['repayments'],2)

    def test_incomplete_money_posting_cannot_commit_and_linked_movements_are_immutable(self):
        buy,sell,seq=self.match()
        r=self.receipt(self.b,order=buy,fill=seq)
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute('PRAGMA foreign_keys=ON')
            with self.assertRaises(sqlite3.IntegrityError), db:
                db.execute("""INSERT INTO movements(ref,uid,wallet,asset,free_delta,held_delta,free_after,held_after,reason,created)
                    SELECT 'uncommitted-delivery',uid,wallet,asset,free_delta,held_delta,free_after,held_after,reason,created
                    FROM movements WHERE seq=?""",(r['movements'][0]['seq'],))
            with self.assertRaises(sqlite3.IntegrityError), db:
                db.execute('UPDATE movements SET free_delta=free_delta+1 WHERE seq=?',(r['movements'][0]['seq'],))
            with self.assertRaises(sqlite3.IntegrityError), db:
                db.execute('DELETE FROM fills WHERE seq=?',(seq,))
            with self.assertRaises(sqlite3.IntegrityError), db:
                db.execute('UPDATE fills SET price=price+1 WHERE seq=?',(seq,))
            self.assertEqual(db.execute('SELECT count(*) FROM spot_delivery_pending').fetchone(),(0,))
            self.assertEqual(db.execute('PRAGMA foreign_key_check').fetchall(),[])
        self.assertEqual(self.totals()['receipts'],1)

    def test_new_device_revokes_wallet_proof_access_and_freeze_keeps_read_access(self):
        from test_email_security import new_device
        order,_,seq=self.match()
        url=API+'receipt?'+urlencode(dict(order=order,fill=seq))
        before=self.f.api(url,self.b)
        device=new_device()
        self.f.api(url,self.b,device=device,want=401)
        proof=self.f.email_proof('device',self.credentials,device)
        replacement=self.f.api('/login',data={**self.credentials,**proof},device=device)['token']
        self.f.api(url,self.b,want=401)
        self.assertEqual(self.f.api(url,replacement,device=device),before)
        self.f.cmd(self.admin,'user_control',target=self.buyer,field='frozen',value=True,reason='交割核对')
        self.assertEqual(self.f.api(url,replacement,device=device),before)

    def test_fee_journal_discrepancy_blocks_customer_proof_and_is_detected_by_auditor(self):
        self.fees(500,1000)
        order,_,seq=self.match()
        with closing(sqlite3.connect(self.f.db)) as db:
            saved=db.execute('SELECT journal FROM trade_fill_fees WHERE fill_seq=? AND order_id=?',(seq,order)).fetchone()[0]
            db.execute('UPDATE trade_fill_fees SET journal=? WHERE fill_seq=? AND order_id=?',('detached/buy',seq,order));db.commit()
            self.receipt(self.b,order=order,fill=seq,want=422)
            report=self.f.api(API+'audit',self.admin)
            self.assertGreater(report['mismatches'],0)
            self.assertIn(seq,[r['id'] for r in report['issues']])
            db.execute('UPDATE trade_fill_fees SET journal=? WHERE fill_seq=? AND order_id=?',(saved,seq,order));db.commit()
        self.assertEqual(self.totals()['receipts'],1)

    def test_read_only_archives_distinguish_absent_and_incomplete_financial_schemas(self):
        from fixture import BIN
        from test_ledger_recovery import command
        order,_,seq=self.match()
        # The reconciliation runs on a disposable copy; neither the service nor
        # its live money can see the deliberately incomplete schema below.
        target=self.f.path/'audit-copy.sqlite3'
        with closing(sqlite3.connect(self.f.db)) as source, closing(sqlite3.connect(target)) as db:
            source.backup(db)
        self.assertTrue(command(self.f,'audit-c2c',db=target)['summary']['activityAvailable'])
        with closing(sqlite3.connect(target)) as db,db:
            db.execute('DROP TRIGGER c2c_activity_message')
        result=subprocess.run([str(BIN),'audit-c2c'],env={**self.f.env,'EXCHANGE_DB':str(target)},capture_output=True,text=True,timeout=15)
        self.assertNotEqual(result.returncode,0)
        summary=json.loads(result.stdout.splitlines()[-1])['summary']
        self.assertFalse(summary['activityAvailable'])
        self.assertGreater(summary['activityDifferences'],0)
        self.assertEqual(self.receipt(self.b,order=order,fill=seq)['evidence'],'posted')
        with closing(sqlite3.connect(target)) as db,db:
            before_deliveries(db)
        self.assertFalse(command(self.f,'audit-spot-settlements',db=target)['available'])
        with closing(sqlite3.connect(target)) as db,db:
            db.execute('CREATE TABLE spot_delivery_pending(singleton PRIMARY KEY)')
        command(self.f,'audit-spot-settlements',db=target,ok=False)


class ExactSettlementArithmetic(unittest.TestCase):
    def test_verifier_handles_one_atomic_unit_and_products_beyond_64_bit(self):
        from pathlib import Path
        with closing(sqlite3.connect(':memory:')) as db:
            db.executescript("""
                CREATE TABLE fills(seq INTEGER PRIMARY KEY, venue,symbol,buy,sell,price INTEGER,quantity INTEGER);
                CREATE TABLE orders(id PRIMARY KEY,uid,wallet,venue,symbol,side);
                CREATE TABLE movements(seq INTEGER PRIMARY KEY,uid,wallet,asset,reason,ref,free_delta INTEGER,held_delta INTEGER);
                CREATE TABLE receipts(fill_seq INTEGER PRIMARY KEY,journal,buy_cash,buy_coin,sell_coin,sell_cash);
                INSERT INTO orders VALUES('bid','buyer','spot','spot','ETH','buy'),('ask','seller','spot','spot','ETH','sell');
                INSERT INTO receipts VALUES(1,'proof',1,2,3,4);
                INSERT INTO fills VALUES(1,'spot','ETH','bid','ask',0,0);
                INSERT INTO movements VALUES(1,'buyer','spot','USDT','买入成交扣款','proof',0,0),
                    (2,'buyer','spot','ETH','买入成交交割','proof',0,0),(3,'seller','spot','ETH','卖出成交交割','proof',0,0),
                    (4,'seller','spot','USDT','卖出成交到账','proof',0,0);
            """)
            definition=Path(__file__).resolve().parents[1]/'src/spot_deliveries/verification.sql'
            db.executescript(definition.read_text().format(view='verified',source='receipts'))
            limit=2**63-1
            for price,qty in [(199001000000,3000000),(limit,100000000),(99999999,limit),
                              (100000001,limit-100000000000),(1,100000001),(99999999,99999999)]:
                gross=price*qty//100000000
                self.assertLessEqual(gross,limit)
                db.execute('UPDATE fills SET price=?,quantity=?',(price,qty))
                db.execute('UPDATE movements SET free_delta=? WHERE seq=2',(qty,))
                db.execute('UPDATE movements SET held_delta=? WHERE seq=3',(-qty,))
                for got in (gross,gross-1):
                    db.execute('UPDATE movements SET held_delta=? WHERE seq=1',(-got,))
                    db.execute('UPDATE movements SET free_delta=? WHERE seq=4',(got,))
                    self.assertEqual(bool(db.execute('SELECT * FROM verified').fetchall()),got==gross,(price,qty,got))
