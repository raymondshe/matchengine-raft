"""Funded close-all requests, real limit books and durable execution across restarts."""
from fixture import perp_sample
import json
import copy
import socket
import subprocess
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier
from urllib.error import URLError
from urllib.parse import urlencode

from fixture import BIN,Instance
from test_platform import PlatformCase


class CloseAll(PlatformCase):
    sandbox=True

    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f=Instance(sandbox=True).__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.admin=self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        self.support=self.f.api('/login',data=self.f.staff['客服坐席'])['token']
        self.owner,self.uid,self.creds=self.account('portfolio')
        self.peer,self.pid,_=self.account('counterparty')
        self.maker,self.mid,_=self.account('liquidity')

    def account(self,name):
        t,uid,creds=self.user(name)
        self.f.cmd(t,'sandbox_fund')
        self.move(t,'futures',800)
        return t,uid,creds

    def limit(self,t,symbol,side,q,px,**opts):
        return self.order(t,side,q,px,sym=symbol,venue='perp',leverage=5,**opts)

    def lot(self,side,symbol,q,price):
        self.limit(self.owner,symbol,side,q,price)
        self.assertEqual(self.limit(self.peer,symbol,'sell' if side=='buy' else 'buy',q,price)['state'],'filled')
        return self.f.api('/positions/risk?symbol='+symbol+'USDT',self.owner)['selected']['id']

    def quote(self,t=None):
        return self.f.api('/positions/close-all/quote',t or self.owner)

    def start(self,quote=None,nonce=None,t=None,**opts):
        return self.f.cmd(t or self.owner,'position_close_all',authorization=(quote or self.quote())['authorization'],nonce=nonce,**opts)

    def detail(self,batch,t=None,**query):
        return self.f.api('/positions/close-all/'+batch+'?'+urlencode(query),t or self.owner)

    def finish(self,batch):
        self.wait_for(lambda:self.detail(batch)['batch']['state']!='running')
        return self.detail(batch)

    def sql(self,statement,args=()):
        with closing(sqlite3.connect(self.f.db)) as db,db:
            return db.execute(statement,args).fetchall()

    def hold_worker(self):
        self.sql("""CREATE TRIGGER test_hold_processor BEFORE UPDATE OF turn_ms ON close_batches
                    BEGIN SELECT RAISE(ABORT,'fixture paused before commit'); END""")

    def unlock(self):
        self.sql('DROP TRIGGER test_hold_processor')

    def test_multiple_markets_cancel_only_own_futures_commit_partial_fill_and_wallet(self):
        long=self.lot('buy','SOL','1','100')
        short=self.lot('sell','ETH','.2','2000')
        reduce=self.limit(self.owner,'SOL','sell','.4',109,intent='close',contract=long)['id']
        opening=self.limit(self.owner,'ETH','buy','.02',1900)['id']
        fixed=self.f.cmd(self.owner,'position_exit',contract=long,symbol='SOL',workingType='mark',sizeMode='all',
                         takeProfit={'trigger':'105','execution':'market'},strategy='fixed')['id']
        trail=self.f.cmd(self.owner,'position_exit',contract=long,symbol='SOL',workingType='contract',
                         sizeMode='all',strategy='trailing',callbackRate='1')['id']
        self.move(self.owner,'spot',75)
        spot=self.order(self.owner,'buy','.025','1900',sym='ETH')['id']
        self.limit(self.maker,'SOL','buy','.65','99.5')
        self.limit(self.maker,'ETH','sell','.2','2050')
        preview=self.quote()
        self.assertEqual((preview['orders'],preview['conditions'],preview['released']),(2,2,'7.6'))
        self.assertEqual([(r['symbol'],r['side'],r['quantity'],r['bound']) for r in preview['positions']],
                         [('ETH','short','0.2','2200'),('SOL','long','1','90')])
        nonce=uuid.uuid4().hex
        first=self.start(preview,nonce);record=self.finish(first['id'])
        self.assertEqual(self.start(preview,nonce),first)
        self.assertEqual(record['batch']['state'],'done')
        self.assertEqual([(r['filled'],r['remaining']) for r in record['totals']],[('0.2','0'),('0.65','0.35')])
        self.assertEqual(set(x['state'] for x in record['items']),{'filled','partial'})
        orders=self.detail(first['id'],view='orders')['items']
        self.assertEqual({r['id'] for r in orders},{reduce,opening})
        self.assertEqual({r['id'] for r in self.detail(first['id'],view='conditions')['items']},{fixed,trail})
        self.assertEqual(self.sql('SELECT state FROM orders WHERE id=?',(spot,)),[('open',)])
        self.assertEqual(self.sql('SELECT free_delta,held_delta FROM movements WHERE ref=?',(first['id'],)),[(760000000,-760000000)])
        self.assertEqual([(r['contract'],r['remaining']) for r in self.detail(first['id'],filter='residual')['items']],[(long,'0.35')])
        self.assertEqual(self.sql("SELECT state FROM contracts WHERE id=?",(short,)),[('settled',)])
        self.assertEqual(self.sql("SELECT count(*) FROM orders WHERE uid=? AND state='open' AND venue='perp'",(self.uid,)),[(0,)])

    def test_repaired_counterparty_lots_follow_requested_exposure_and_exclude_new_owner_trades(self):
        old=self.lot('buy','SOL','1',100)
        self.hold_worker()
        batch=self.start()['id']
        self.limit(self.maker,'SOL','sell','.4',101)
        self.limit(self.peer,'SOL','buy','.4',101,intent='close',contract=old)
        self.limit(self.owner,'SOL','buy','.2',99)
        self.limit(self.peer,'SOL','sell','.2',99)
        self.limit(self.maker,'SOL','buy','1',98)
        self.assertEqual(self.detail(batch)['totals'][0]['waiting'],2)
        self.unlock()
        result=self.finish(batch)
        self.assertEqual((result['totals'][0]['quantity'],result['totals'][0]['filled']),('1','1'))
        self.assertEqual({row['root'] for row in result['items']},{old})
        self.assertEqual({(row['filled'],row['moved']) for row in result['items']},{('0.6','0.4'),('0.4','0')})
        self.assertEqual(self.sql("SELECT quantity FROM contracts WHERE buyer=? AND state='open'",(self.uid,)),[(20000000,)])

    def test_restart_timeout_freeze_and_stop_cannot_resume_cancelled_authority(self):
        self.lot('buy','SOL','.2',100)
        self.hold_worker()
        self.limit(self.maker,'SOL','buy','.2',99)
        first=self.start()['id']
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=True,reason='核查')
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=False,reason='核查结束')
        self.assertEqual(self.detail(first)['items'][0]['state'],'stopped')
        second=self.start()['id']
        self.f.cmd(self.peer,'stop_close_all',id=second,want=422)
        self.f.cmd(self.owner,'stop_close_all',id=second)
        third=self.start()['id'];self.f.stop()
        self.sql('UPDATE close_batches SET until_ms=0 WHERE id=?',(third,))
        self.unlock();self.f.start()
        self.assertEqual(self.finish(third)['batch']['reason'],'本批即时执行时限已过')
        self.assertEqual(self.sql("SELECT count(*) FROM orders WHERE uid=? AND intent='close'",(self.uid,)),[(0,)])
        new=self.start()['id']
        self.assertEqual(self.finish(new)['totals'][0]['filled'],'0.2')

    def test_device_replay_foreign_reads_stale_terms_and_concurrent_confirmation(self):
        self.lot('buy','SOL','.3',100)
        first=self.quote()
        self.start(first,t=self.peer,want=422)
        self.limit(self.owner,'SOL','buy','.1',96)
        self.start(first,want=422)
        q=self.quote();alter=json.loads(json.dumps(q))
        alter['authorization']['terms']['limits'][0]['price']='60'
        self.start(alter,want=422)
        self.f.api('/command',self.owner,{'kind':'position_close_all','authorization':q['authorization']},uuid.uuid4().hex,401,device=uuid.uuid4().hex*2)
        n=uuid.uuid4().hex;self.assertEqual(self.f.api('/positions/close-all/receipt',self.owner,{'abandon':True},n)['status'],'abandoned')
        self.start(q,n,want=422)
        gate=Barrier(6)
        def submit(i):
            gate.wait(timeout=6)
            return self.start(q,nonce=uuid.uuid4().hex,want=(200,422))
        with ThreadPoolExecutor(6) as workers:results=list(workers.map(submit,range(6)))
        accepted=[r for r in results if 'id' in r]
        self.assertEqual(len(accepted),1)
        batch=accepted[0]['id']
        final=self.finish(batch)
        self.assertEqual((final['totals'][0]['filled'],final['totals'][0]['remaining']),('0','0.3'))
        self.f.api('/positions/close-all/'+batch,self.peer,want=404)
        self.f.api('/positions/close-all/'+batch+'?scope=platform',self.support,want=403)
        self.assertEqual(self.detail(batch,self.admin,scope='platform')['batch']['owner'],self.uid)
        self.assertEqual(self.f.api('/positions/close-all',self.peer)['items'],[])
        cursor=str(self.sql("SELECT seq FROM close_batches WHERE id=?",(batch,))[0][0])
        self.f.api('/positions/close-all?before='+cursor,self.peer,want=422)
        self.assertEqual(self.f.api('/positions/close-all?before='+cursor,self.owner)['items'],[])
        self.f.api('/positions/close-all?before='+cursor+'&scope=platform',self.support,want=403)
        self.assertEqual(self.f.api('/positions/close-all?before='+cursor+'&scope=platform',self.admin)['items'],[])

    def test_native_manual_reservation_after_confirm_and_real_restart(self):
        cid=self.lot('buy','SOL','1',100);self.hold_worker();nonce=uuid.uuid4().hex
        batch=self.start(nonce=nonce)['id']
        new=self.limit(self.owner,'SOL','sell','.4','108',intent='close',contract=cid)['id']
        self.limit(self.maker,'SOL','buy','1','98')
        self.f.stop();self.unlock();self.f.start()
        received=self.f.api('/positions/close-all/receipt',self.owner,{},nonce)
        self.assertEqual(received['batch']['id'],batch)
        done=self.finish(batch)
        self.assertEqual((done['items'][0]['filled'],done['items'][0]['remaining']),('0.6','0.4'))
        self.assertEqual(self.sql('SELECT state,remaining FROM orders WHERE id=?',(new,)),[('open',40000000)])
        paid=self.f.api('/positions/close-all/receipt',self.owner,{'abandon':True},nonce)
        self.assertEqual(paid['status'],'posted')
        self.assertFalse(self.detail(batch,view='orders')['items'])

    def test_cancellation_only_and_domain_error_do_not_leave_phantom_market_orders(self):
        self.assertIsNone(self.quote()['authorization'])
        maker=self.limit(self.owner,'SOL','buy','1',98)
        record=self.start()
        self.assertEqual(record['state'],'done')
        self.assertEqual(self.detail(record['id'])['totals'],[])
        self.assertEqual(self.detail(record['id'],view='orders')['items'][0]['id'],maker['id'])
        self.lot('sell','BNB','.25',400)
        started=self.start()['id'];done=self.finish(started)
        self.assertEqual(done['items'][0]['state'],'unfilled')
        self.assertIsNone(done['items'][0]['order'])
        self.assertEqual(self.sql("SELECT count(*) FROM orders WHERE uid=? AND kind='market'",(self.uid,)),[(0,)])
        self.assertEqual(self.wallet(self.owner,'futures',field='held'),20)

    def test_atomic_rollback_signed_device_switch_and_recovery(self):
        self.lot('buy','SOL','.4',100)
        order=self.limit(self.owner,'SOL','buy','.2',95)['id']
        review=self.quote()
        new_session=self.f.api('/login',data=self.creds)['token']
        self.f.api('/positions/close-all/quote',self.owner,want=401)
        self.owner=new_session
        self.start(review,want=422)
        review=self.quote();nonce=uuid.uuid4().hex
        before=self.wallet(self.owner,'futures',field='held')
        self.sql("CREATE TRIGGER fail_close BEFORE UPDATE OF state ON orders WHEN NEW.state='cancelled' BEGIN SELECT RAISE(ABORT,'fixture ledger interruption'); END")
        self.start(review,nonce=nonce,want=500)
        self.assertEqual(self.wallet(self.owner,'futures',field='held'),before)
        self.assertEqual(self.sql('SELECT state FROM orders WHERE id=?',(order,)),[('open',)])
        self.assertEqual(self.f.api('/positions/close-all/receipt',self.owner,{},nonce)['status'],'missing')
        self.sql('DROP TRIGGER fail_close')
        record=self.finish(self.start(review,nonce=nonce)['id'])
        self.assertEqual(record['batch']['released'],'3.8')
        self.assertEqual(self.sql('SELECT count(*) FROM close_batches'),[(1,)])

    def test_confirmed_bound_blocks_adverse_reprice_and_missing_fresh_mark(self):
        self.lot('buy','SOL','1',100)
        self.limit(self.maker,'SOL','buy','.75',91)
        self.hold_worker();batch=self.start()['id']
        self.f.prices['SOL']=80
        with closing(sqlite3.connect(self.f.db)) as db, db:
            perp_sample(db,'SOL',int(time.time()*1000),80*10**8)
        self.unlock()
        finished=self.finish(batch)
        self.assertEqual((finished['items'][0]['bound'],finished['items'][0]['state']),('90','unfilled'))
        self.assertIn('保护价',finished['items'][0]['reason'])
        self.sql("DELETE FROM mark_samples WHERE symbol='SOL'")
        self.assertIsNone(self.quote()['authorization'])
        self.assertEqual(self.sql("SELECT count(*) FROM orders WHERE uid=? AND intent='close'",(self.uid,)),[(0,)])

    def test_paginated_child_fills_private_and_admin_audit_independently_checks_journal(self):
        self.lot('buy','SOL','.6',100)
        self.limit(self.owner,'SOL','buy','.1',95)
        for px in [99,98,97]:self.limit(self.maker,'SOL','buy','.2',px)
        first=self.start()['id'];result=self.finish(first);oid=result['items'][0]['order']
        url='/positions/close-all/'+first+'/fills?order='+oid+'&limit=1'
        page=self.f.api(url,self.owner)
        prices=[]
        while True:
            prices.extend(r['price'] for r in page['items'])
            if not page['next']:break
            page=self.f.api(url+'&before='+page['next'],self.owner)
        self.assertEqual(prices,['97','98','99'])
        self.f.api(url,self.peer,want=404)
        self.f.api(url+'&scope=platform',self.support,want=403)
        self.assertEqual(self.f.api(url+'&scope=platform',self.admin)['owner'],self.uid)
        audit='/positions/close-all/'+first+'/audit'
        self.f.api(audit,self.owner,want=403)
        self.assertEqual(self.f.api(audit,self.admin)['mismatches'],0)
        self.f.cli('audit-close-all')
        self.sql("UPDATE movements SET free_delta=free_delta-1 WHERE ref=?",(first,))
        self.assertEqual(self.f.api(audit,self.admin)['walletDifferences'],1)
        self.sql("UPDATE movements SET free_delta=free_delta+1 WHERE ref=?",(first,))
        self.sql("UPDATE close_totals SET fill_atoms=fill_atoms+1")
        self.assertEqual(self.f.api(audit,self.admin)['totalDifferences'],1)
        self.sql("UPDATE close_totals SET fill_atoms=fill_atoms-1")
        self.sql("UPDATE close_legs SET child=NULL WHERE batch=(SELECT seq FROM close_batches WHERE id=?)",(first,))
        self.assertEqual(self.f.api(audit,self.admin)['orderDifferences'],1)
        self.sql("UPDATE close_legs SET child=? WHERE batch=(SELECT seq FROM close_batches WHERE id=?)",(oid,first))
        self.f.cli('audit-close-all')

    def test_recoverable_failure_in_one_account_allows_other_portfolios_to_finish(self):
        lot=self.lot('buy','SOL','.2',100)
        self.sql("CREATE TRIGGER fail_one_leg BEFORE UPDATE OF state ON close_legs WHEN OLD.contract='"+lot+"' AND OLD.is_long=1 AND NEW.state<>'waiting' BEGIN SELECT RAISE(ABORT,'fixture interrupted one customer'); END")
        self.limit(self.maker,'SOL','buy','.2',99)
        self.limit(self.maker,'SOL','sell','.2',101)
        first=self.start()['id']
        self.wait_for(lambda:self.sql("SELECT turn_ms>created_ms FROM close_batches WHERE id=?",(first,))[0][0]==1)
        second=self.start(self.quote(self.peer),t=self.peer)['id']
        self.wait_for(lambda:self.detail(second,self.peer)['batch']['state']=='done',5)
        self.assertEqual(self.detail(second,self.peer)['totals'][0]['filled'],'0.2')
        self.assertEqual(self.detail(first)['batch']['state'],'running')
        self.sql('DROP TRIGGER fail_one_leg')
        self.assertEqual(self.finish(first)['totals'][0]['filled'],'0.2')
        self.f.cli('audit-close-all')

    def test_two_live_servers_accept_each_others_quotes_and_never_close_a_lot_twice(self):
        self.lot('buy','SOL','.8',100)
        self.limit(self.maker,'SOL','buy','.8',99)
        self.limit(self.maker,'SOL','sell','.8',101)
        self.hold_worker()
        with socket.socket() as available:
            available.bind(('127.0.0.1',0));port=available.getsockname()[1]
        other=copy.copy(self.f);other.base='http://127.0.0.1:'+str(port)
        process=subprocess.Popen([str(BIN),'serve-c2c-sandbox'],env={**self.f.env,'EXCHANGE_SANDBOX_BIND':'127.0.0.1:'+str(port)},
                                 stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            def ready():
                self.assertIsNone(process.poll())
                try:return other.api('/health')['status']=='ok'
                except URLError:return False
            self.wait_for(ready)
            buy_review=self.quote();sell_review=other.api('/positions/close-all/quote',self.peer)
            one=other.cmd(self.owner,'position_close_all',authorization=buy_review['authorization'])['id']
            two=self.start(sell_review,t=self.peer)['id']
            self.unlock()
            self.wait_for(lambda:all(self.detail(key,t)['batch']['state']=='done' for key,t in ((one,self.owner),(two,self.peer))))
            for key,t in [(one,self.owner),(two,self.peer)]:
                record=other.api('/positions/close-all/'+key,t)
                self.assertEqual((record['totals'][0]['filled'],record['totals'][0]['remaining']),('0.8','0'))
                self.assertEqual(self.f.api('/positions/close-all/'+key+'/audit',self.admin)['mismatches'],0)
            self.assertFalse(self.sql("SELECT id FROM contracts WHERE state='open' AND (buyer IN (?,?) OR seller IN (?,?))",(self.uid,self.pid,self.uid,self.pid)))
            self.assertEqual(self.sql("SELECT count(*) FROM close_legs WHERE child IS NOT NULL"),[(2,)])
        finally:
            process.terminate();process.wait(timeout=7)

    def test_upgrade_adds_empty_history_and_preserves_working_positions_and_collateral(self):
        contract=self.lot('buy','SOL','.7',100)
        self.limit(self.owner,'SOL','sell','.2',106,intent='close',contract=contract)
        condition=self.f.cmd(self.owner,'position_exit',contract=contract,symbol='SOL',sizeMode='all',workingType='mark',
                             stopLoss={'execution':'market','trigger':'94'})['id']
        self.f.stop()
        def previous(db):
            return [db.execute('SELECT * FROM '+table+' ORDER BY rowid').fetchall() for table in ('contracts','orders','wallets','movements','exit_plans','commands')]
        with closing(sqlite3.connect(self.f.db)) as db,db:
            original=previous(db)
            db.executescript("""DROP TRIGGER close_stop_restricted; DROP INDEX close_open_orders;
              DROP INDEX close_armed_conditions; DROP INDEX close_wallet_journal; DROP TABLE close_legs;
              DROP TABLE close_totals; DROP TABLE close_cancellations; DROP TABLE close_batches;""")
        self.f.start()
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(previous(db),original)
            self.assertFalse(db.execute('PRAGMA foreign_key_check').fetchall())
        self.assertEqual(self.f.api('/positions/close-all',self.owner)['items'],[])
        q=self.quote()
        self.assertEqual((q['positions'][0]['quantity'],q['orders'],q['conditions']),('0.7',1,1))
        b=self.start(q)['id'];self.finish(b)
        self.assertEqual(self.detail(b,view='conditions')['items'][0]['id'],condition)
        self.f.cli('audit-close-all')
