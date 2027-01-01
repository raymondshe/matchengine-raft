"""Opt-in isolated auto top-up, private risk boundaries and authenticated receipts."""
import json
import sqlite3
import subprocess
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from fixture import BIN
from test_c2c_incoming import second_service
from test_isolated_markets import IsolatedMarketCase


class MarginTopups(IsolatedMarketCase):
    def account(self, symbol='ETH'):
        return self.me(self.owner)['marginAccounts'][symbol]

    def enable(self, enabled=True, revision='0', sym='ETH', **options):
        return self.f.cmd(self.owner,'margin_auto_topup',symbol=sym,enabled=enabled,ruleRevision='1',expectedRevision=revision,**options)

    def ledger(self, sym='ETH', who=None, query=''):
        return self.f.api('/margin/topups?symbol='+sym+query,who or self.owner)['items']

    def long(self):
        self.fund(1300)
        self.credit(self.owner,1,native=True)
        self.move(self.owner,'margin:ETH',1,'ETH')
        self.f.cmd(self.owner,'borrow',symbol='ETH',asset='USDT',quantity='1000')
        self.move(self.owner,'funding',1000,source='margin:ETH')

    def set_mark(self, sym, price):
        self.f.prices[sym]=price
        self.wait_for(lambda:self.account(sym)['markPrice']==str(price))

    def report(self):
        return self.f.api('/margin/topups/audit',self.admin)

    def tearDown(self):
        self.assertEqual(self.report()['mismatches'],0,self.report())
        super().tearDown()

    def test_chart_reads_only_the_authenticated_account_and_selected_pair(self):
        self.long()
        self.enable()
        url = '/margin/risk?symbol=ETH'
        account = self.f.api(url, self.owner)
        self.assertEqual((account['owner'], account['symbol']), (self.uid, 'ETH'))
        full = self.account()
        for key in ('symbol', 'wallet', 'autoTopUp'):
            self.assertEqual(account['account'][key], full[key])
        self.assertEqual(account['account']['risk']['call']['direction'], 'down')
        for key in ('markPrice', 'callPercent', 'liquidationPercent', 'targetPercent'):
            actual = account['account'] if key == 'markPrice' else account['account']['risk']
            expected = full if key == 'markPrice' else full['risk']
            self.assertEqual(actual[key], expected[key])
        other = self.f.api(url, self.book)
        self.assertEqual(other['owner'], self.bid)
        self.assertFalse(other['account']['autoTopUp']['enabled'])
        self.assertIsNone(other['account']['risk']['call']['price'])
        self.assertFalse(self.f.api('/margin/risk?symbol=SOL', self.owner)['account']['autoTopUp']['enabled'])
        self.f.api(url, want=401)
        self.f.api(url, self.owner, want=401, device='a'*64)
        path = url + '&uid=' + self.bid
        requested = Request(self.f.base + '/api' + path,
                            headers=self.f.request_headers(path, 'GET', token=self.owner))
        with self.assertRaises(HTTPError) as denied:
            urlopen(requested, timeout=5).close()
        with denied.exception as response:
            self.assertEqual(response.status, 400)
        self.f.api('/margin/risk?symbol=DOGE', self.owner, want=422)

    def test_settings_device_replay_stale_revision_and_no_market_crossover(self):
        for sym in ('ETH','BTC','BNB','SOL'):
            a=self.account(sym)
            self.assertEqual(a['risk']['liquidation'],{'direction':'none','price':None})
            self.assertEqual(a['autoTopUp']['revision'],'0')
            self.assertFalse(a['autoTopUp']['enabled'])
        nonce=uuid.uuid4().hex
        with second_service(self.f) as other:
            def open_policy(server):
                return server.cmd(self.owner,'margin_auto_topup',symbol='BTC',enabled=True,ruleRevision='1',expectedRevision='0',nonce=nonce)
            with ThreadPoolExecutor(4) as pool:
                receipts=list(pool.map(open_policy,[self.f,other,self.f,other]))
        self.assertTrue(all(r==receipts[0] for r in receipts))
        self.assertTrue(self.account('BTC')['autoTopUp']['enabled'])
        self.assertFalse(self.account('ETH')['autoTopUp']['enabled'])
        self.enable(sym='BTC',enabled=False,revision='0',want=409)
        self.enable(sym='BTC',enabled=False,revision='1',amount='1',want=422)
        self.f.api('/command',self.owner,dict(kind='margin_auto_topup',enabled=False,symbol='BTC',ruleRevision='1',expectedRevision='1'),uuid.uuid4().hex,401,device='a'*64)
        self.enable(sym='BTC',enabled=False,revision='1')
        self.assertEqual(self.account('BTC')['autoTopUp']['revision'],'2')
        self.assertEqual(self.report()['policies'],2)
        self.f.api('/margin/topups/audit',self.owner,want=403)
        self.f.api('/margin/topups?scope=platform',self.support,want=403)

    def test_quote_then_base_lots_only_required_funds_support_context_and_signed_restore(self):
        self.long()
        self.move(self.owner,'spot',100)
        self.credit(self.owner,'.3',native=True)
        self.move(self.owner,'spot','.3','ETH')
        self.collateral('BTC',100)
        self.enable()
        original=self.account()['risk']
        self.assertEqual(original['call']['direction'],'down')
        self.assertGreaterEqual(Decimal(original['call']['price']),1220)
        self.assertGreaterEqual(Decimal(original['liquidation']['price']),1100)
        with second_service(self.f):
            self.set_mark('ETH',1200)
            self.wait_for(lambda:len(self.ledger())==1)
        row=self.ledger()[0]
        self.assertEqual((row['quotePaid'],row['status'],row['symbol']),('100','applied','ETH'))
        self.assertGreaterEqual(Decimal(row['basePaid']),Decimal('0.16666666'))
        self.assertLess(Decimal(row['basePaid']),Decimal('.167'))
        self.assertEqual(row['afterRatio'],'1.50')
        self.assertEqual(self.wallet(self.owner,'margin:BTC'),100)
        self.assertEqual(self.wallet(self.owner,'spot'),0)
        self.assertEqual(self.ledger(who=self.book),[])
        self.f.api('/margin/topups?id='+row['id'],self.book,want=404)
        self.f.api('/margin/topups?symbol=BTC&before='+row['seq'],self.owner,want=422)
        self.f.api('/margin/topups?symbol=ETH&before='+row['seq'],self.book,want=422)
        self.assertEqual(self.ledger(who=self.admin,query='&scope=platform')[0],row)
        key={'type':'margin_topup','id':row['id']}
        tid=self.f.cmd(self.owner,'ticket',receipt=key,body='请核对这笔自动补仓')['id']
        card=self.f.api('/tickets/'+tid+'/messages',self.admin)['caseReceipt']
        self.assertEqual(card['current']['topUp'],row)
        self.assertEqual(card['initial'],card['current'])
        selected=self.f.api('/tickets/records?type=margin_topup',self.owner)['items']
        self.assertEqual(selected[0]['key']['id'],row['id'])
        self.f.cli('audit-support')
        from test_ledger_recovery import command
        priv=self.f.path/'review.agekey'
        recipient=command(self.f,'ledger-recovery-key',priv)['recipient']
        authority=command(self.f,'ledger-backup-authority')['authority']
        command(self.f,'backup-ledger',recipient,self.f.path/'backup')
        command(self.f,'restore-ledger',self.f.path/'backup',authority,priv,self.f.path/'review')
        copy=self.f.path/'review/exchange.sqlite3'
        self.assertEqual(command(self.f,'audit-margin-topups',db=copy),self.report())

    def test_insufficient_spot_is_atomic_and_rechecks_after_new_collateral(self):
        self.long()
        self.move(self.owner,'spot',10)
        self.move(self.owner,'spot',50)
        self.order(self.owner,'buy','.02',1900) # 38 USDT stays reserved on a real spot order
        self.enable()
        self.set_mark('ETH',1200)
        self.wait_for(lambda:len(self.ledger())==1)
        fail=self.ledger()[0]
        self.assertEqual((fail['status'],fail['spotQuoteBefore'],fail['quotePaid'],fail['basePaid']),('insufficient','22','0','0'))
        self.assertEqual(self.wallet(self.owner,'spot'),22)
        self.f.stop();self.f.start()
        self.assertEqual(len(self.ledger()),1)
        self.move(self.owner,'spot',400)
        self.wait_for(lambda:len(self.ledger())==2)
        applied=self.ledger()[0]
        self.assertEqual(applied['status'],'applied')
        self.assertEqual(applied['basePaid'],'0')
        self.assertEqual(self.wallet(self.owner,'spot','USDT','held'),38)
        page=self.f.api('/margin/topups?symbol=ETH&limit=1',self.owner)
        self.assertEqual(self.f.api('/margin/topups?symbol=ETH&before='+page['next'],self.owner)['items'],[fail])
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT count(*) FROM movements WHERE ref=?',(fail['id'],)).fetchone(),(0,))

    def test_short_upper_boundary_and_disabled_market_never_uses_spot(self):
        self.fund(1,'BNB');self.collateral('BNB',250)
        self.f.cmd(self.owner,'borrow',symbol='BNB',quantity='.4',asset='BNB')
        self.move(self.owner,'funding','.4','BNB',source='margin:BNB')
        self.move(self.owner,'spot',180)
        self.enable(sym='SOL')
        self.set_mark('BNB',520)
        a=self.account('BNB');self.assertTrue(a['risk']['atCall'])
        self.assertEqual(a['risk']['call']['direction'],'up')
        self.assertEqual(a['risk']['liquidation']['direction'],'up')
        self.assertEqual(self.wallet(self.owner,'spot'),180)
        self.assertEqual(self.ledger('BNB'),[])
        self.enable(sym='BNB')
        self.wait_for(lambda:len(self.ledger('BNB'))==1)
        r=self.ledger('BNB')[0]
        self.assertGreaterEqual(Decimal(r['quotePaid']),62)
        self.assertLess(Decimal(r['quotePaid']),63)
        self.assertEqual(self.account('BNB')['status'],'healthy')
        self.assertEqual(self.ledger('SOL'),[])

    def test_disabled_or_unfunded_authorization_falls_through_to_actual_liquidation(self):
        self.long()
        self.move(self.owner,'spot',5)
        self.enable()
        self.set_mark('ETH',1050)
        self.order(self.book,'buy',1,1050)
        self.wait_for(lambda:self.principal('ETH')==0,34)
        self.assertEqual(self.ledger()[0]['status'],'insufficient')
        self.assertEqual(self.wallet(self.owner,'spot'),5)
        self.assertGreater(self.wallet(self.book,'spot','ETH'),0)
        self.assertEqual(self.f.api('/margin/history?symbol=ETH',self.owner)['items'][0]['source'],'liquidation')

    def test_storage_rolls_back_both_coins_and_auditor_detects_changed_historical_receipts(self):
        self.long()
        self.move(self.owner,'spot',100)
        self.credit(self.owner,'.4',native=True);self.move(self.owner,'spot','.4','ETH')
        self.enable()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("CREATE TRIGGER stop_topup BEFORE INSERT ON margin_topups BEGIN SELECT RAISE(ROLLBACK,'local storage interruption'); END")
        self.set_mark('ETH',1200)
        time.sleep(9)
        self.assertEqual(self.wallet(self.owner,'spot'),100)
        self.assertEqual(self.wallet(self.owner,'spot','ETH'),Decimal('.4'))
        self.assertEqual(self.ledger(),[])
        with closing(sqlite3.connect(self.f.db)) as db,db: db.execute('DROP TRIGGER stop_topup')
        self.wait_for(lambda:len(self.ledger())==1)
        dest=self.f.path/'changed.sqlite3'
        with closing(sqlite3.connect(self.f.db)) as src,closing(sqlite3.connect(dest)) as db, db:
            src.backup(db)
            db.execute('UPDATE margin_topups SET quote_free=quote_free+1000000')
            db.execute("UPDATE margin_topup_debt_checks SET interest=interest+17 WHERE asset='USDT'")
            db.execute("UPDATE movements SET reason='changed' WHERE reason='逐仓自动补仓划入' AND asset='ETH'")
        proc=subprocess.run([BIN,'audit-margin-topups'],env={**self.f.env,'EXCHANGE_DB':str(dest)},capture_output=True,text=True)
        self.assertNotEqual(proc.returncode,0)
        issues={r['check'] for r in json.loads(proc.stdout)['issues']}
        self.assertTrue({'risk_allocation','wallet_snapshot','transfer_count','unpaired_transfer','accrued_debt','loan_checkpoint'}<=issues,issues)

    def test_frozen_accounts_stale_marks_and_disabling_never_spend_spot_balance(self):
        self.long()
        self.move(self.owner,'spot',400)
        self.enable()
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=True,reason='test account hold')
        self.set_mark('ETH',1200)
        time.sleep(9)
        self.assertEqual(self.ledger(),[])
        self.enable(enabled=False,revision='1')
        self.enable(enabled=True,revision='2',want=403)
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=False,reason='test hold cleared')
        self.f.mark_times['ETH']=1
        with closing(sqlite3.connect(self.f.db)) as db, db:db.execute("DELETE FROM spot_reference_samples WHERE symbol='ETH'")
        self.enable(revision='2')
        self.assertFalse(self.account()['fresh'])
        self.assertIsNone(self.account()['risk']['atCall'])
        time.sleep(9)
        self.assertEqual(self.wallet(self.owner,'spot'),400)
        self.assertEqual(self.ledger(),[])
        self.f.mark_times.pop('ETH')
        self.wait_for(lambda:len(self.ledger())==1)
        self.assertEqual(self.ledger()[0]['policyRevision'],'3')

    def test_shared_spot_source_cannot_be_spent_twice_across_two_markets_or_two_services(self):
        self.long()
        self.fund(1,'BNB')
        self.collateral('BNB',250)
        self.f.cmd(self.owner,'borrow',symbol='BNB',asset='BNB',quantity='.4')
        self.move(self.owner,'funding','.4','BNB',source='margin:BNB')
        self.move(self.owner,'spot',325)
        self.enable()
        self.enable(sym='BNB')
        with second_service(self.f):
            self.f.prices.update(ETH=1200,BNB=520)
            self.wait_for(lambda:len(self.ledger('ETH'))==len(self.ledger('BNB'))==1)
        results=[self.ledger('ETH')[0],self.ledger('BNB')[0]]
        self.assertCountEqual([r['status'] for r in results],['applied','insufficient'])
        paid=sum(Decimal(r['quotePaid']) for r in results)
        self.assertEqual(self.wallet(self.owner,'spot'),325-paid)
        self.assertEqual(self.report()['applied'],1)

    def test_shortfall_rearms_after_observed_recovery_and_stops_on_full_repayment(self):
        self.long();self.enable()
        self.set_mark('ETH',1200)
        self.wait_for(lambda:len(self.ledger())==1)
        def waiting():
            with closing(sqlite3.connect(self.f.db)) as db:
                return db.execute('SELECT count(*) FROM margin_topups WHERE shortfall_open=1').fetchone()[0]
        self.assertEqual(waiting(),1)
        self.set_mark('ETH',1600)
        self.wait_for(lambda:waiting()==0)
        self.set_mark('ETH',1200)
        self.wait_for(lambda:len(self.ledger())==2)
        self.assertEqual(waiting(),1)
        self.move(self.owner,'margin:ETH',1002)
        self.f.cmd(self.owner,'repay',symbol='ETH',asset='USDT',repayAll=True)
        self.assertEqual(waiting(),0)
        self.assertTrue(all(r['status']=='insufficient' for r in self.ledger()))
