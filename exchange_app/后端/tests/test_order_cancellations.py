"""End-to-end batch cancellations against isolated exchange accounts, books and wallets."""
import copy
import socket
import sqlite3
import subprocess
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier
from urllib.error import URLError
from fixture import BIN
from test_c2c_express import ExpressCase
from test_spot_conditions import leg


class BulkOrders(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a,self.uid,self.creds=self.user('bulk-owner')
        self.b,self.other,_=self.user('bulk-counter')
        for token in (self.a,self.b):
            self.credit(token,6000);self.move(token,'spot',4000);self.move(token,'futures',1000)
            self.credit(token,2,native=True);self.move(token,'spot',2,'ETH')

    def quote(self,t=None,**scope):
        return self.f.api('/orders/cancel-all/quote',t or self.a,{**dict(wallet='spot',symbol='all',side='all',category='all'),**scope})

    def accept(self,q,t=None,nonce=None,want=200):
        return self.f.cmd(t or self.a,'cancel_all_orders',nonce=nonce or q['id'],authorization=q['authorization'],want=want)

    def receipt(self,id,t=None,want=200,query=''):
        return self.f.api('/orders/cancel-all/'+id+query,t or self.a,want=want)

    def order_state(self,oid,t=None):
        return self.f.api('/orders/receipt?order='+oid,t or self.a)['detail']

    def audit(self,q):
        r=self.f.api('/orders/cancel-all/'+q['id']+'/audit',self.admin)
        self.assertEqual(r['mismatches'],0,r);self.f.cli('audit-cancel-orders')

    def amend(self,oid,left,price,token=None):
        token=token or self.a;r=self.order_state(oid,token)
        return self.f.cmd(token,'amend_order',id=oid,venue=r['venue'],wallet=r['wallet'],symbol=r['symbol'],remaining=left,price=price,
                          expected={k:r[k] for k in ['revision','price','quantity','remaining']})

    def sql(self,q,args=()):
        with closing(sqlite3.connect(self.f.db,timeout=9)) as db,db:
            return db.execute(q,args).fetchall()

    def test_partial_fills_multiple_assets_new_orders_and_foreign_positions_are_preserved(self):
        bought=self.order(self.a,'buy','.1','1900')['id'];sold=self.order(self.a,'sell','.2','2100')['id']
        btc=self.order(self.a,'buy','.001','55000',sym='BTC')['id']
        external=self.order(self.b,'buy','.02','1850')['id']
        fut=self.order(self.a,'sell','.01','2090',venue='perp',leverage=5)['id']
        q=self.quote(symbol='ETH')
        self.assertEqual((q['count'],q['orders'],q['conditions']),(2,2,0))
        self.assertEqual({a['asset']:a['reserved'] for a in q['assets']},{'USDT':'190','ETH':'0.2'})
        self.order(self.b,'sell','.04',1900)
        new=self.order(self.a,'sell','.05',2101)['id']
        out=self.accept(q)
        self.assertEqual(out['result']['count'],2)
        self.assertEqual({a['asset']:a['released'] for a in out['result']['assets']},{'USDT':'114','ETH':'0.2'})
        detail=self.receipt(out['id']);r=next(x for x in detail['items'] if x['order']==bought)
        self.assertEqual((r['filled'],r['quantity'],r['released']),('0.04','0.06','114'))
        self.assertEqual(self.order_state(sold)['state'],'cancelled')
        for oid,t in [(btc,self.a),(new,self.a),(fut,self.a),(external,self.b)]:self.assertEqual(self.order_state(oid,t)['state'],'open')
        self.assertEqual(self.wallet(self.a,'spot',field='held'),55)
        self.assertEqual(self.wallet(self.a,'spot','ETH','held'),Decimal('.05'))
        self.assertEqual(self.order_state(bought)['filled'],'0.04')
        self.assertEqual(self.f.api('/orders/receipt?order='+bought,self.a)['items'][0]['amount'],'76')
        self.assertEqual(self.accept(q),out);self.audit(q)

    def test_same_id_amend_replace_and_filled_before_confirmation_do_not_expand_consent(self):
        keep=self.order(self.a,'buy','.1',1800)['id'];replace=self.order(self.a,'buy','.1',1801)['id']
        done=self.order(self.a,'buy','.03',1890)['id']
        q=self.quote(category='orders',side='buy')
        self.amend(keep,'.05','1800');new=self.amend(replace,'.1','1802')['id']
        self.order(self.b,'sell','.03',1890)
        out=self.accept(q)
        self.assertEqual((out['reviewed'],out['result']['count'],out['result']['assets']),(3,0,[]))
        self.assertEqual(self.order_state(keep)['remaining'],'0.05')
        self.assertEqual(self.order_state(new)['state'],'open');self.assertEqual(self.order_state(done)['state'],'filled')
        self.assertEqual(self.accept(self.quote(side='buy'))['result']['count'],2);self.audit(q)

    def spot_plans(self):
        self.order(self.a,'sell','.01',2000);self.order(self.b,'buy','.01',2000)
        def plan(take,stop,side='buy'):
            return self.f.cmd(self.a,'spot_condition',wallet='spot',side=side,symbol='ETH',quantity='.1',takeProfit=take,stopLoss=stop)
        return plan

    def test_oco_group_count_and_backup_collateral_follow_working_maker_after_partial_fill(self):
        plan=self.spot_plans()
        group=plan(leg('maker',1950),leg('market',2100,2050));standalone=plan(None,leg('limit',2110,2120))
        plain=self.order(self.a,'sell','.05',2200)['id']
        q=self.quote(category='conditions');self.assertEqual(q['count'],2)
        self.assertEqual(q['assets'][0]['reserved'],'421')
        self.order(self.b,'sell','.04',1950)
        out=self.accept(q);detail=self.receipt(out['id'])
        self.assertEqual(out['result']['assets'][0]['released'],'328')
        self.assertEqual(len(detail['items']),2)
        active=next(r for r in detail['items'] if r['id']==group['id'])
        self.assertEqual((active['filled'],active['quantity'],active['released']),('0.04','0.06','117'))
        self.assertEqual(self.order_state(group['makerId'])['state'],'cancelled')
        self.assertEqual(self.order_state(plain)['state'],'open')
        self.assertEqual(self.wallet(self.a,'spot',field='held'),0);self.audit(q)
        self.assertEqual(self.quote(category='conditions')['authorization'],None)

    def test_condition_that_triggers_after_review_cancels_its_limit_child_only(self):
        plan=self.spot_plans()
        g=plan(None,leg('limit',2040,2100));q=self.quote(category='conditions')
        self.order(self.b,'sell','.01',2100);self.order(self.a,'buy','.01',2100)
        r=self.f.api('/spot/conditions?id='+g['id'],self.a)['items'][0]
        self.assertEqual(r['state'],'working')
        later=self.order(self.a,'buy','.01',2039)['id']
        out=self.accept(q);one=self.receipt(out['id'])['items'][0]
        self.assertEqual((one['id'],one['order'],one['released']),(g['id'],r['order']['id'],'204'))
        self.assertEqual(self.order_state(later)['state'],'open');self.audit(q)

    def test_isolated_margin_repayment_preserves_original_opt_out_and_pool_ledger(self):
        self.credit(self.admin,2,native=True)
        self.f.cmd(self.admin,'fund_pool',asset='ETH',quantity='2')
        self.move(self.a,'margin:ETH',1000)
        req=dict(wallet='margin',sideEffectType='MARGIN_BUY',maxBorrow='.05')
        auto=self.order(self.a,'sell','.05',2100,**req)['id']
        keep=self.order(self.a,'sell','.05',2110,autoRepayAtCancel=False,**req)['id']
        self.order(self.a,'sell','.04',2200)
        q=self.quote(wallet='margin:ETH',category='orders');self.assertEqual(q['assets'],[{'asset':'ETH','reserved':'0.1','repayCap':'0.05'}])
        r=self.accept(q);self.assertEqual(r['result']['assets'],[{'asset':'ETH','released':'0.1','repaid':'0.05','available':'0.05'}])
        items={i['id']:i for i in self.receipt(r['id'])['items']}
        self.assertTrue(items[auto]['loanReceipt']);self.assertIsNone(items[keep]['loanReceipt'])
        self.assertEqual(self.wallet(self.a,'margin:ETH','ETH'),Decimal('.05'))
        self.assertEqual(self.sql("SELECT principal FROM loans WHERE uid=? AND asset='ETH'",(self.uid,)),[(5000000,)])
        self.audit(q)

    def test_futures_open_close_fixed_and_trailing_cancel_independently_of_positions(self):
        self.order(self.b,'sell','.2',2000,venue='perp',leverage=5)
        self.order(self.a,'buy','.2',2000,venue='perp',leverage=5)
        cid=self.f.api('/positions/risk?symbol=ETHUSDT',self.a)['selected']['id']
        self.order(self.a,'sell','.04',2100,venue='perp',intent='close',contract=cid)
        self.order(self.a,'buy','.1',1900,venue='perp',leverage=5)
        self.f.cmd(self.a,'position_exit',symbol='ETH',contract=cid,sizeMode='all',workingType='mark',stopLoss={'trigger':'1850','execution':'market'})
        self.f.cmd(self.a,'position_exit',symbol='ETH',contract=cid,sizeMode='all',workingType='mark',strategy='trailing',callbackRate='2')
        both=self.quote(wallet='futures');self.assertEqual((both['orders'],both['conditions']),(2,2))
        positions=self.sql('SELECT id,quantity,long_margin,short_margin,state FROM contracts');before=self.wallet(self.a,'futures')
        scope=self.quote(wallet='futures',category='conditions',side='sell')
        self.accept(scope);self.assertEqual({i['kind'] for i in self.receipt(scope['id'])['items']},{'fixed','trailing'})
        self.assertEqual(self.wallet(self.a,'futures'),before)
        all_out=self.accept(both)
        self.assertEqual((all_out['result']['count'],all_out['result']['assets'][0]['released']),(2,'38'))
        self.assertEqual(self.sql('SELECT id,quantity,long_margin,short_margin,state FROM contracts'),positions)
        self.assertFalse(self.sql('SELECT 1 FROM trailing_terms WHERE active=1'))
        self.audit(scope);self.audit(both)

    def test_competing_nonces_scope_tampering_separate_roles_and_lost_response_across_restart(self):
        self.order(self.a,'sell','.25',2100);q=self.quote();nonce=uuid.uuid4().hex
        forged=copy.deepcopy(q);forged['authorization']['terms']['scope']['wallet']='futures'
        self.accept(forged,want=422);self.accept(q,self.b,want=422)
        self.f.api('/orders/cancel-all/quote',self.support,q['scope'],want=422)
        self.f.api('/orders/cancel-all/quote',data=q['scope'],want=401)
        barrier=Barrier(8)
        def submit(_):
            barrier.wait(timeout=8);return self.accept(q,nonce=nonce)
        with ThreadPoolExecutor(8) as pool:out=list(pool.map(submit,range(8)))
        self.assertTrue(all(r==out[0] for r in out));self.accept(q,nonce=uuid.uuid4().hex,want=422)
        self.f.stop();self.f.start()
        record=self.f.api('/orders/cancel-all/receipt',self.a,{'id':q['id'],'abandon':False},nonce)
        self.assertEqual(record['batch'],out[0])
        self.f.api('/orders/cancel-all/receipt',self.a,{'id':str(uuid.uuid4()),'abandon':False},nonce,want=422)
        self.receipt(q['id'],self.b,404);self.receipt(q['id'],self.support,404)
        self.f.api('/orders/cancel-all?scope=platform',self.support,want=403)
        self.assertEqual(self.receipt(q['id'],self.admin,query='?scope=platform')['items'],self.receipt(q['id'])['items'])
        self.audit(q)

    def test_device_takeover_and_explicit_abandon_invalidate_prior_confirmations(self):
        self.order(self.a,'sell','.1',2100);q=self.quote()
        self.f.api('/orders/cancel-all/receipt',self.a,dict(id=q['id'],abandon=True),q['id'])
        self.accept(q,want=422)
        self.accept(q,nonce=uuid.uuid4().hex,want=422)
        another=self.quote()
        device=uuid.uuid4().hex*2
        credentials={**self.creds,**self.f.email_proof('device',self.creds,device)}
        fresh=self.f.api('/login',data=credentials,device=device)['token']
        self.f.api('/command',self.a,{'kind':'cancel_all_orders','authorization':another['authorization']},another['id'],401)
        self.f.api('/command',fresh,{'kind':'cancel_all_orders','authorization':another['authorization']},another['id'],422,device=device)
        new=self.f.api('/orders/cancel-all/quote',fresh,another['scope'],device=device)
        self.assertEqual(new['count'],1)
        self.f.api('/command',fresh,{'kind':'cancel_all_orders','authorization':new['authorization']},new['id'],device=device)
        self.audit(new)

    def test_paging_is_owned_and_an_interrupted_ledger_operation_rolls_back_the_book(self):
        for amount in ['.02','.03','.04']:self.order(self.a,'sell',amount,2100)
        q=self.quote()
        self.sql("CREATE TRIGGER fail_batch_release BEFORE INSERT ON movements WHEN NEW.reason='批量撤单解冻' BEGIN SELECT RAISE(ABORT,'test blocked journal');END")
        try:self.accept(q,want=500)
        finally:self.sql('DROP TRIGGER fail_batch_release')
        self.assertEqual(self.quote()['count'],3);self.assertEqual(self.wallet(self.a,'spot','ETH','held'),Decimal('.09'))
        self.assertEqual(self.f.api('/orders/cancel-all',self.a)['items'],[])
        posted=self.accept(q);a=self.receipt(q['id'],query='?limit=1')
        b=self.receipt(q['id'],query='?limit=1&before='+a['next'])
        self.assertNotEqual(a['items'][0]['id'],b['items'][0]['id'])
        self.order(self.b,'buy','.01',1900);other=self.quote(self.b);self.accept(other,self.b)
        self.receipt(other['id'],self.b,422,query='?before='+a['next'])
        self.sql("UPDATE order_cancel_items SET order_hold=order_hold+1 WHERE subject=?",(a['items'][0]['id'],))
        self.assertEqual(self.receipt(q['id'],query='?limit=1&before='+a['next'])['result'],posted['result'])
        audit=self.f.api('/orders/cancel-all/'+q['id']+'/audit',self.admin)
        self.assertGreater(audit['ledger'],0);self.assertGreater(audit['command'],0)

    def test_pages_and_recovery_require_the_original_account_receipt(self):
        self.order(self.a,'buy','.08',1850)
        q=self.quote();confirmed=self.accept(q)
        key=(self.uid,q['id'])
        (original,),=self.sql('SELECT result FROM commands WHERE uid=? AND nonce=?',key)
        path='/orders/cancel-all/receipt'
        lookup=dict(id=q['id'],abandon=False)
        for damaged in ['null',original.replace(self.uid,self.other)]:
            self.sql('UPDATE commands SET result=? WHERE uid=? AND nonce=?',(damaged,*key))
            self.receipt(q['id'],want=503)
            self.f.api(path,self.a,lookup,want=503,nonce=q['id'])
            self.assertEqual(self.f.api('/orders/cancel-all/'+q['id']+'/audit',self.admin)['command'],1)
        self.sql('UPDATE commands SET result=? WHERE uid=? AND nonce=?',(original,*key))
        self.assertEqual(self.f.api(path,self.a,lookup,nonce=q['id'])['batch'],confirmed)
        self.assertEqual(self.receipt(q['id'])['result'],confirmed['result'])
        self.audit(q)

    def test_two_active_services_serialize_fill_and_cancel_across_the_same_book(self):
        ask=self.order(self.a,'sell','.1',2100)['id'];q=self.quote()
        with socket.socket() as sock:sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
        other=copy.copy(self.f);other.base='http://127.0.0.1:'+str(port)
        proc=subprocess.Popen([str(BIN),'serve'],env={**self.f.env,'EXCHANGE_BIND':'127.0.0.1:'+str(port)},stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            def ready():
                self.assertIsNone(proc.poll())
                try:return other.api('/health')['status']=='ok'
                except URLError:return False
            self.wait_for(ready)
            barrier=Barrier(2)
            def submit(cancel):
                barrier.wait(timeout=5)
                if cancel:return self.accept(q)
                return other.cmd(self.b,'order',side='buy',quantity='.04',price='2100',symbol='ETH',venue='spot',type='limit',timeInForce='IOC')
            with ThreadPoolExecutor(2) as pool:batch,trade=pool.map(submit,[True,False])
            item=self.receipt(q['id'])['items'][0]
            self.assertIn(trade['filled'],('0','0.04'));self.assertEqual(item['filled'],trade['filled'])
            self.assertEqual(Decimal(item['released'])+Decimal(item['filled']),Decimal('.1'))
            self.assertEqual(self.order_state(ask)['state'],'cancelled')
            self.assertEqual(self.wallet(self.a,'spot','ETH','held'),0);self.audit(q)
        finally:proc.terminate();proc.wait(timeout=7)

    def test_triggered_perpetual_child_keeps_its_original_plan_identity_when_batch_arrives(self):
        self.order(self.b,'sell','.2',2000,venue='perp',leverage=5)
        self.order(self.a,'buy','.2',2000,venue='perp',leverage=5)
        lot=self.f.api('/positions/risk?symbol=ETHUSDT',self.a)['selected']['id']
        plan=self.f.cmd(self.a,'position_exit',symbol='ETH',contract=lot,sizeMode='all',workingType='mark',
                        takeProfit={'trigger':'2050','execution':'limit','price':'2060'})
        q=self.quote(wallet='futures',category='conditions')
        self.f.prices['ETH']=2051
        self.wait_for(lambda:self.sql('SELECT state FROM exit_plans WHERE id=?',(plan['id'],))==[('triggered',)])
        child=self.sql('SELECT order_id FROM exit_plans WHERE id=?',(plan['id'],))[0][0]
        self.assertEqual(self.order_state(child)['state'],'open')
        actual=self.accept(q)
        self.assertEqual((actual['result']['conditions'],actual['result']['orders']),(1,0))
        item=self.receipt(q['id'])['items'][0]
        self.assertEqual((item['id'],item['order'],item['released']),(plan['id'],child,'0'))
        self.assertEqual(self.order_state(child)['state'],'cancelled')
        self.assertEqual(self.sql("SELECT state,quantity FROM contracts WHERE id=?",(lot,)),[('open',20000000)])
        self.audit(q)

    def test_upgrade_adds_empty_batch_history_without_changing_prior_orders_and_fill_receipts(self):
        ask=self.order(self.a,'sell','.1',2100)['id'];self.order(self.b,'buy','.04',2100)
        before=self.order_state(ask);funds=self.wallet(self.a,'spot','ETH','held')
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DROP TABLE order_cancel_items');db.execute('DROP TABLE order_cancel_batches')
        self.f.start()
        self.assertEqual(self.f.api('/orders/cancel-all',self.a)['items'],[])
        self.assertEqual(self.order_state(ask),before);self.assertEqual(self.wallet(self.a,'spot','ETH','held'),funds)
        q=self.quote();self.accept(q);self.assertEqual(self.receipt(q['id'])['items'][0]['filled'],'0.04');self.audit(q)
