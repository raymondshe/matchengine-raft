"""C2C cancellation responsibility, response deadlines and escrow versus real payment."""
import copy
import socket
import socketserver
import subprocess
import time
import uuid
import sqlite3
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier, Thread
from email import policy
from email.parser import BytesParser
from urllib.error import URLError
from fixture import BIN
from test_c2c_express import ExpressCase
from test_mail_transport import Relay, certificate
from test_c2c_reviews import ReviewHelpers


class Cancellations(ReviewHelpers):
    def setUp(self):
        self.m,self.mid,self.b,self.bid,self.ad=self.users()

    def rows(self,sql,args=()):
        with closing(sqlite3.connect(self.f.db,timeout=8)) as db, db:
            return db.execute(sql,args).fetchall()

    def order_id(self,rail='bank'):
        return self.new(self.b,self.ad,'2',rail)

    def receipt(self,oid,token=None,suffix='',want=200):
        return self.f.api('/c2c/orders/'+oid+suffix,token or self.b,want=want)

    def quote(self,oid,token=None,want=200):
        return self.f.api('/c2c/orders/'+oid+'/cancel-quote',token or self.b,want=want)

    def step(self,t,oid,action='cancel',want=200,nonce=None,**more):
        return self.f.cmd(t,'p2p_step',id=oid,step=action,want=want,nonce=nonce,**more)

    def ask(self,oid,reason='seller_requested',**opts):
        return self.step(self.b,oid,cancelReason=reason,unpaid=True,**opts)

    def agree(self,oid,seq,**more):
        return self.step(self.m,oid,'cancel_accept',request=seq,unpaid=True,**more)

    def account(self,t=None):
        return self.f.api('/p2p/me?c2c=paged',t or self.b)['cancellation']

    def audit(self):
        r=self.f.api('/c2c/reconciliation',self.admin)['summary']
        self.assertEqual((r['cancellationDifferences'],r['mismatches']),(0,0))
        self.f.cli('audit-c2c')

    def age_request(self,seq):
        past=int(time.time()*1000)-500
        self.rows('UPDATE c2c_cancellations SET opened_ms=?,due_ms=? WHERE seq=?',(past-600000,past,seq))

    def test_confirmation_keeps_escrow_until_seller_decides_and_links_each_receipt(self):
        before=self.money(self.m,self.b);oid=self.order_id('wechat')
        quote=self.quote(oid)
        self.assertEqual((quote['order'],quote['quantity'],quote['fiat'],quote['silent'],quote['responseMs']),(oid,'2','14',False,600000))
        self.quote(oid,self.m,404);self.quote(oid,self.support,404)
        self.step(self.b,oid,cancelReason='seller_details',unpaid=False,want=422)
        self.step(self.b,oid,unpaid=True,want=422)
        self.step(self.b,oid,expectedOutcome='direct',want=422)
        nonce=uuid.uuid4().hex
        case=self.ask(oid,'seller_details',nonce=nonce,expectedOutcome='waiting')
        self.assertEqual(self.ask(oid,'seller_details',nonce=nonce,expectedOutcome='waiting'),case)
        original=self.f.api('/c2c/operations/receipt',self.b,dict(action='cancel',target=oid),nonce)
        self.assertEqual(original['item'],case)
        one=self.receipt(oid);self.assertEqual((one['state'],one['destination']),('pending','escrow'))
        self.assertEqual(self.money(self.m,self.b),before)
        self.assertEqual(one['cancellations'][0]['state'],'waiting')
        self.assertEqual(self.rows('SELECT remaining FROM ads WHERE id=?',(self.ad,)),[(78*10**8,)])
        self.assertTrue(self.account(self.m)['waitingForMe'])
        self.assertFalse(self.account()['waitingForMe'])
        self.step(self.b,oid,'cancel_accept',request=case['request'],unpaid=True,want=422)
        self.agree(oid,'9999999',want=422)
        self.step(self.m,oid,'cancel_accept',request=case['request'],unpaid=False,want=422)
        self.f.api('/c2c/orders/'+oid,self.support,want=404)
        self.f.api('/command',self.m,dict(kind='p2p_step',id=oid,step='cancel_accept',request=case['request'],unpaid=True),uuid.uuid4().hex,401,device=uuid.uuid4().hex*2)
        key=uuid.uuid4().hex
        gate=Barrier(6)
        def accepted(i):
            gate.wait(timeout=5)
            return self.agree(oid,case['request'],nonce=key)
        with ThreadPoolExecutor(6) as pool:answers=list(pool.map(accepted,range(6)))
        self.assertTrue(all(a==answers[0] for a in answers))
        receipt=self.receipt(oid)
        self.assertEqual((receipt['state'],receipt['destination'],receipt['cancellations'][0]['bucket']),('cancelled','ad','seller'))
        self.assertEqual(receipt['events'][-1]['actor'],'seller')
        self.assertEqual(self.account()['seller'],1)
        self.assertFalse(self.account(self.m)['waitingForMe'])
        self.assertEqual(self.money(self.m,self.b),before)
        self.assertEqual(self.rows('SELECT remaining FROM ads WHERE id=?',(self.ad,)),[(80*10**8,)])
        admin_case=self.receipt(oid,self.admin)['cancellations'][0]
        self.assertEqual({k:v for k,v in admin_case.items() if k!='notices'},
                         {k:v for k,v in receipt['cancellations'][0].items() if k!='notices'})
        self.assertEqual({n['event'] for n in admin_case['notices']},{'confirm','accepted'})
        self.audit()

    def test_inactive_ad_returns_coins_to_wallet_once_and_bond_stays_held(self):
        oid=self.order_id('alipay');case=self.ask(oid)
        self.f.cmd(self.m,'unlist',id=self.ad)
        prior=self.wallet(self.m)
        self.agree(oid,case['request'])
        self.assertEqual(self.wallet(self.m),prior+2)
        self.assertEqual(self.wallet(self.m,'merchant_bond',field='held'),100)
        r=self.receipt(oid);self.assertEqual(r['destination'],'seller')
        self.assertEqual([(m['free'],m['held']) for m in r['movements']],[('2','-2')]);self.audit()

    def test_original_payment_expiry_cannot_preempt_confirmation_restart_and_after_sale(self):
        oid=self.order_id();seq=self.ask(oid)['request']
        self.rows('UPDATE p2p_orders SET deadline=? WHERE id=?',(int(time.time())-3,oid))
        self.f.stop();self.f.start()
        self.assertEqual(self.receipt(oid)['state'],'pending')
        self.f.cmd(self.b,'c2c_after_sale',id=oid,issue='paid_after_cancel',reason='核对已转账',want=422)
        self.step(self.b,oid,'cancel_withdraw',request=seq,want=422)
        self.f.cmd(self.b,'sandbox_pay',id=oid,want=422)
        self.age_request(seq)
        self.wait_for(lambda:self.receipt(oid)['state']=='cancelled')
        r=self.receipt(oid);self.assertEqual((r['cancellations'][0]['state'],r['events'][-1]['action']),('automatic','cancel_timeout'))
        self.assertIsNone(r['events'][-1]['actor']);self.assertEqual(self.account()['seller'],1)
        self.f.cmd(self.b,'c2c_after_sale',id=oid,issue='paid_after_cancel',reason='核对转账')
        self.agree(oid,seq,want=422);self.audit()

    def test_late_payment_dispute_or_freeze_retires_cancel_authority(self):
        oid=self.order_id();seq=self.ask(oid)['request']
        self.rows('UPDATE p2p_orders SET deadline=? WHERE id=?',(int(time.time())-4,oid))
        self.step(self.b,oid,'dispute',reason='已汇款请核查')
        self.assertEqual(self.receipt(oid)['cancellations'][0]['state'],'review')
        self.agree(oid,seq,want=422)
        oth=self.order_id();other_seq=self.ask(oth)['request']
        self.f.cmd(self.admin,'user_control',target=self.mid,field='frozen',value=True,reason='资金复核')
        self.assertEqual((self.receipt(oth)['state'],self.receipt(oth)['cancellations'][0]['state']),('disputed','review'))
        self.f.cmd(self.admin,'user_control',target=self.mid,field='frozen',value=False,reason='解除账户冻结')
        self.agree(oth,other_seq,want=422)
        self.assertEqual(self.account()['seller'],0);self.audit()

    def test_racing_payment_and_seller_confirmation_settle_only_one_branch_on_each_rail(self):
        for rail in ('alipay','wechat','bank'):
            oid=self.order_id(rail);seq=self.ask(oid)['request']
            gate=Barrier(2)
            def submit(side):
                gate.wait(timeout=5)
                if side:return self.agree(oid,seq,want=(200,422))
                return self.f.cmd(self.b,'sandbox_pay',id=oid,want=(200,422))
            with ThreadPoolExecutor(2) as pool:out=list(pool.map(submit,[0,1]))
            self.assertEqual(sum('error' in r for r in out),1)
            r=self.receipt(oid)
            if r['state']=='paid':
                self.assertIsNotNone(r['payment']);self.assertEqual(r['cancellations'][0]['state'],'paid')
                n=uuid.uuid4().hex;proof=self.f.release_proof(self.m,oid,n)
                self.step(self.m,oid,'release',nonce=n,verification=proof)
                self.assertEqual(self.receipt(oid)['destination'],'buyer')
            else:
                self.assertEqual((r['state'],r['destination']),('cancelled','ad'));self.assertIsNone(r['payment'])
        self.audit()

    def test_chat_wait_uses_only_unanswered_buyer_messages_and_rechecks_reviewed_result(self):
        oid=self.order_id()
        ask=lambda t,body:self.f.cmd(t,'p2p_message',order=oid,body=body)['seq']
        first=ask(self.b,'请核对收款通道')
        self.rows('UPDATE c2c_messages SET at_ms=at_ms-899000 WHERE seq=?',(first,))
        self.assertFalse(self.quote(oid)['silent'])
        self.rows('UPDATE c2c_messages SET at_ms=at_ms-3000 WHERE seq=?',(first,))
        self.assertTrue(self.quote(oid)['silent'])
        ask(self.m,'已收到留言')
        self.ask(oid,'seller_silent',expectedOutcome='unanswered',want=422)
        more=ask(self.b,'请再次核对')
        self.rows('UPDATE c2c_messages SET at_ms=at_ms-905000 WHERE seq=?',(more,))
        ask(self.b,'补充留言')
        self.assertTrue(self.quote(oid)['silent'])
        self.ask(oid,'seller_silent',expectedOutcome='waiting',want=422)
        self.ask(oid,'seller_silent',expectedOutcome='unanswered')
        r=self.receipt(oid)['cancellations'][0]
        self.assertEqual((r['chat'],r['bucket'],r['state']),(more,'seller','unanswered'));self.audit()

    def test_withdraw_reapply_and_keyset_cursors_stay_with_order_and_role(self):
        one=self.order_id();two=self.order_id()
        first=self.ask(one)['request']
        self.step(self.b,one,'cancel_withdraw',request=first)
        second=self.ask(one)['request']
        third=self.ask(two)['request']
        self.agree(one,first,want=422)
        page=self.f.api('/c2c/orders?state=cancel_inbox&limit=1',self.m)
        self.assertEqual((page['items'][0]['id'],page['next']),(two,third))
        self.agree(two,third)
        nextpage=self.f.api('/c2c/orders?state=cancel_inbox&limit=1&before='+third,self.m)
        self.assertEqual([o['id'] for o in nextpage['items']],[one])
        self.f.api('/c2c/orders?state=cancel_inbox&limit=1&before='+third,self.b,want=422)
        a=self.receipt(one,suffix='?limit=1');self.assertEqual((a['cancellations'][0]['id'],a['nextCancellation']),(second,second))
        self.assertEqual(self.receipt(one,suffix='?limit=1&cancelBefore='+second)['cancellations'][0]['state'],'withdrawn')
        self.receipt(one,suffix='?cancelBefore='+third,want=422)
        self.agree(one,second);self.audit()

    def test_two_quota_buckets_enforce_hall_and_express_and_restore_at_utc_midnight(self):
        oid=self.order_id();self.ask(oid,'buyer_changed',expectedOutcome='direct')
        timeout=self.order_id();self.rows('UPDATE p2p_orders SET deadline=? WHERE id=?',(int(time.time())-1,timeout))
        self.wait_for(lambda:self.receipt(timeout)['state']=='expired')
        pre=self.f.api('/c2c/express/quote',self.b,dict(side='buy',unit='USDT',amount='2',channel='bank'))['quote']
        o=self.order_id();nonce=uuid.uuid4().hex
        original=self.step(self.b,o,nonce=nonce)
        a=self.account();self.assertEqual((a['buyer'],a['seller'],a['restricted']),(3,0,True))
        self.assertEqual(self.step(self.b,o,nonce=nonce),original)
        self.f.cmd(self.b,'p2p_order',ad=self.ad,quantity='1',channel='bank',want=422)
        self.f.cmd(self.b,'p2p_order',ad=pre['ad'],quantity=pre['quantity'],channel=pre['channel'],expressQuote=pre['proof'],want=422)
        self.f.api('/c2c/express/quote',self.b,dict(side='sell',unit='USDT',amount='1',channel='bank'),want=422)
        self.assertGreater(self.wallet(self.b),0)
        self.rows('UPDATE c2c_cancellations SET opened_ms=opened_ms-86400000,ended_ms=ended_ms-86400000 WHERE buyer=?',(self.bid,))
        self.assertFalse(self.account()['restricted'])
        for _ in range(3):
            oid=self.order_id();self.agree(oid,self.ask(oid)['request'])
        self.assertEqual((self.account()['buyer'],self.account()['seller'],self.account()['restricted']),(0,3,True))
        raw=self.f.api('/c2c/market?owner='+self.mid)['shop']
        self.assertEqual((raw['closed30d'],raw['assessed30d'],raw['completed30d']),(6,3,0))
        self.audit()

    def test_unprocessed_due_cancellations_already_count_and_refresh_after_worker_recovers(self):
        first=self.order_id()
        self.step(self.b,first)
        old=[self.order_id() for _ in range(2)]
        now=int(time.time())
        # Suspend only this fixture's queue retries so the next request races the worker backlog deterministically.
        with closing(sqlite3.connect(self.f.db)) as db,db:
            for i in old:
                db.execute('UPDATE p2p_orders SET deadline=? WHERE id=?',(now-1,i))
                db.execute('UPDATE c2c_pending_deadlines SET retry_ms=? WHERE order_id=?',((now+50)*1000,i))
        self.assertEqual(self.account()['buyer'],3)
        self.f.cmd(self.b,'p2p_order',ad=self.ad,quantity='1',channel='wechat',want=422)
        self.rows('UPDATE c2c_pending_deadlines SET retry_ms=0 WHERE taker=?',(self.bid,))
        self.wait_for(lambda:all(self.receipt(i)['state']=='expired' for i in old))
        self.assertEqual(self.account()['buyer'],3);self.audit()

    def test_maker_buyer_releases_taker_seller_collateral_without_using_its_daily_limit(self):
        ad=self.f.cmd(self.m,'ad',side='buy',price='7',minimum='1',maximum='5',quantity='30',methods=['bank'])['id']
        for _ in range(4):
            oid=self.new(self.b,ad,'2','bank');q=self.quote(oid,self.m)
            self.assertFalse(q['taker']);before=self.wallet(self.b)
            req=self.step(self.m,oid,cancelReason='seller_requested',unpaid=True)['request']
            self.step(self.b,oid,'cancel_accept',request=req,unpaid=True)
            r=self.receipt(oid)
            self.assertEqual((self.wallet(self.b),r['destination'],r['cancellations'][0]['bucket']),(before+2,'seller',None))
        self.assertFalse(self.account(self.m)['restricted']);self.assertEqual(self.account(self.m)['seller'],0);self.audit()

    def test_one_broken_refund_retries_without_holding_other_orders_and_audit_detects_queue_drift(self):
        a,b=self.order_id(),self.order_id()
        self.rows("CREATE TRIGGER fixture_block_cancel BEFORE UPDATE OF state ON p2p_orders WHEN OLD.id='"+a+"' AND NEW.state='expired' BEGIN SELECT RAISE(ABORT,'fixture refund unavailable'); END")
        try:
            self.rows('UPDATE p2p_orders SET deadline=? WHERE id IN (?,?)',(int(time.time())-2,a,b))
            self.wait_for(lambda:self.receipt(b)['state']=='expired')
            self.assertEqual(self.receipt(a)['state'],'pending')
            self.assertEqual(self.receipt(a)['cancellations'],[])
            self.rows('UPDATE c2c_pending_deadlines SET due_ms=due_ms+123 WHERE order_id=?',(a,))
            rep=self.f.api('/c2c/reconciliation',self.admin)['summary']
            self.assertEqual(rep['cancellationDifferences'],1)
            self.rows('UPDATE c2c_pending_deadlines SET due_ms=due_ms-123 WHERE order_id=?',(a,))
        finally:self.rows('DROP TRIGGER fixture_block_cancel')
        self.rows('UPDATE c2c_pending_deadlines SET retry_ms=0 WHERE order_id=?',(a,))
        self.wait_for(lambda:self.receipt(a)['state']=='expired');self.audit()

    def test_notifications_recover_with_stable_message_id_and_keep_recipient_private(self):
        oid=self.order_id()
        # Delay this fixture's first attempt to inspect both user views before delivery.
        self.rows("""CREATE TRIGGER delay_cancel_mail AFTER INSERT ON c2c_cancel_notices WHEN NEW.event='confirm'
                     BEGIN UPDATE c2c_cancel_notices SET ready_ms=ready_ms+600000 WHERE seq=NEW.seq; END""")
        try:
            first=self.ask(oid)['request']
            self.assertEqual(self.receipt(oid)['cancellations'][0]['notices'],[])
            self.assertEqual(self.receipt(oid,self.m)['cancellations'][0]['notices'][0]['state'],'queued')
            self.step(self.b,oid,'cancel_withdraw',request=first)
            again=self.ask(oid)['request']
        finally:self.rows('DROP TRIGGER delay_cancel_mail')
        self.rows("UPDATE c2c_cancel_notices SET ready_ms=0 WHERE request=? AND event='confirm'",(again,))
        def notice(t,event,key):
            history=self.receipt(oid,t)['cancellations']
            return next(n for r in history if r['id']==key for n in r['notices'] if n['event']==event)
        self.wait_for(lambda:notice(self.m,'confirm',again)['state']=='sent')
        self.wait_for(lambda:notice(self.m,'withdrawn',first)['state']=='sent')
        self.assertEqual(notice(self.m,'confirm',first)['state'],'obsolete')
        mail=self.rows("SELECT mail_id FROM c2c_cancel_notices WHERE request=? AND event='confirm'",(again,))[0][0]
        path=self.f.path/'mailbox'/(mail+'.eml')
        before=path.stat().st_ino
        msg=BytesParser(policy=policy.default).parsebytes(path.read_bytes())
        self.assertEqual(str(msg['To']),self.f.api('/auth/security',self.m)['email'])
        self.assertIn('取消申请 #'+again,msg.get_content());self.assertIn(oid,msg.get_content())
        self.assertNotIn('验证码',msg.get_content())
        self.assertEqual(msg['Subject'],'C2C cancellation update')
        self.f.stop()
        self.rows("UPDATE c2c_cancel_notices SET state='sending',ready_ms=0,lease='lost',delivered_ms=NULL,transport=NULL WHERE mail_id=?",(mail,))
        self.f.start()
        self.wait_for(lambda:notice(self.m,'confirm',again)['state']=='sent')
        self.assertEqual((path.stat().st_ino,notice(self.m,'confirm',again)['attempts']),(before,2))
        self.agree(oid,again)
        self.wait_for(lambda:notice(self.b,'accepted',again)['state']=='sent')
        buyer=notice(self.b,'accepted',again)
        self.assertEqual((buyer['party'],buyer['transport']),('buyer','local-mailbox'))
        self.assertTrue({'email','mail_id','lease','recipient'}.isdisjoint(buyer))
        self.assertEqual({n['party'] for n in self.receipt(oid,self.m)['cancellations'][0]['notices']},{'seller'})
        self.f.api('/c2c/orders/'+oid,self.support,want=404)
        self.audit()
        original=self.rows("SELECT * FROM c2c_cancel_notices WHERE request=? AND event='accepted'",(again,))[0]
        self.rows("DELETE FROM c2c_cancel_notices WHERE request=? AND event='accepted'",(again,))
        self.assertEqual(self.f.api('/c2c/reconciliation',self.admin)['summary']['cancellationDifferences'],1)
        # Return this shared fixture's history to a consistent state.
        self.rows('INSERT INTO c2c_cancel_notices VALUES('+','.join('?' for _ in original)+')',original)

    def test_smtp_outage_retries_after_restart_with_escrow_available(self):
        oid=self.order_id();ctx=certificate(self.f.path)
        with socket.socket() as unused:
            unused.bind(('127.0.0.1',0));port=unused.getsockname()[1]
        config=dict(EXCHANGE_SMTP_HOST='localhost',EXCHANGE_SMTP_PORT=str(port),EXCHANGE_SMTP_TLS='implicit',
                    EXCHANGE_SMTP_CA_FILE=str(self.f.path/'root.crt'),EXCHANGE_MAIL_FROM='orders@exchange.test')
        self.f.stop();self.f.env.update(config);self.f.start()
        try:
            req=self.ask(oid)['request']
            read=lambda:self.receipt(oid,self.m)['cancellations'][0]['notices'][0]
            self.wait_for(lambda:read()['attempts']>0 and read()['state']=='queued')
            self.assertEqual(self.receipt(oid)['destination'],'escrow')
            self.move(self.b,'spot',1)
            self.f.stop()
            with socketserver.ThreadingTCPServer(('127.0.0.1',port),Relay) as relay:
                relay.context=ctx;relay.mode='implicit';relay.messages=[];relay.received_plaintext=False
                runner=Thread(target=relay.serve_forever,daemon=True);runner.start()
                try:
                    self.f.start();self.wait_for(lambda:read()['state']=='sent',18)
                    self.assertEqual(read()['transport'],'smtp');self.assertGreaterEqual(read()['attempts'],2)
                    messages=[BytesParser(policy=policy.default).parsebytes(raw) for raw in relay.messages]
                    actual=[msg for msg in messages if oid in msg.get_content()]
                    self.assertEqual(len(actual),1)
                    self.assertIn('取消申请 #'+req,actual[0].get_content())
                    self.assertEqual(str(actual[0]['To']),self.f.api('/auth/security',self.m)['email'])
                    self.assertFalse(relay.received_plaintext)
                finally:relay.shutdown();runner.join(3)
            self.agree(oid,req);self.audit()
        finally:
            self.f.stop()
            for k in config:self.f.env.pop(k,None)
            self.f.start()

    def test_two_instances_race_one_seller_decision_and_drain_original_deadline_once(self):
        order=self.order_id();due=self.order_id();seq=self.ask(order)['request']
        with socket.socket() as port_socket:
            port_socket.bind(('127.0.0.1',0));port=port_socket.getsockname()[1]
        other=copy.copy(self.f);other.base='http://127.0.0.1:'+str(port)
        proc=subprocess.Popen([str(BIN),'serve-c2c-sandbox'],env={**self.f.env,'EXCHANGE_SANDBOX_BIND':'127.0.0.1:'+str(port)},stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            def ready():
                self.assertIsNone(proc.poll())
                try:return other.api('/health')['status']=='ok'
                except URLError:return False
            self.wait_for(ready)
            self.rows('UPDATE p2p_orders SET deadline=? WHERE id=?',(int(time.time())-1,due))
            barrier=Barrier(8);key=uuid.uuid4().hex
            def confirm(i):
                barrier.wait(timeout=5)
                return (other if i%2 else self.f).cmd(self.m,'p2p_step',id=order,step='cancel_accept',request=seq,unpaid=True,nonce=key)
            with ThreadPoolExecutor(8) as pool:out=list(pool.map(confirm,range(8)))
            self.assertTrue(all(r==out[0] for r in out))
            self.wait_for(lambda:self.receipt(due)['state']=='expired')
            self.assertEqual(self.rows("SELECT count(*) FROM c2c_order_events WHERE order_id IN (?,?) AND state IN ('cancelled','expired')",(due,order)),[(2,)])
            self.assertEqual(self.rows('SELECT remaining FROM ads WHERE id=?',(self.ad,)),[(80*10**8,)])
            self.audit()
        finally:proc.terminate();proc.wait(timeout=7)


class ManualAndMigrated(ExpressCase):
    def test_external_payer_reference_supersedes_cancellation_on_all_three_methods(self):
        merchant,_=self.merchant('manual-cancel-shop')
        buyer,_,_=self.user('manual-cancel-buyer')
        rails=('bank','wechat','alipay')
        ad=self.ad(merchant,'7.13',rails=rails)
        for rail in rails:
            oid=self.f.cmd(buyer,'p2p_order',ad=ad,quantity='2',channel=rail)['id']
            req=self.f.cmd(buyer,'p2p_step',id=oid,step='cancel',cancelReason='seller_details',unpaid=True)['request']
            self.f.cmd(buyer,'p2p_step',id=oid,step='paid',payerReference='manual-transfer-'+rail)
            self.f.cmd(merchant,'p2p_step',id=oid,step='cancel_accept',request=req,unpaid=True,want=422)
            self.f.release(merchant,oid)
            result=self.read(buyer,oid)
            self.assertEqual((result['cancellations'][0]['state'],result['destination'],result['payment']),('paid','buyer',None))
            self.assertEqual([e['reference'] for e in result['events'] if e['reference']],['manual-transfer-'+rail])
        self.assertEqual(self.wallet(buyer),6)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_upgrade_keeps_historical_cancellations_unattributed_and_pending_funds_unchanged(self):
        m,_=self.merchant('upgrade-cancel-shop');b,_,_=self.user('upgrade-cancel-buyer');ad=self.ad(m,'7')
        make=lambda:self.f.cmd(b,'p2p_order',ad=ad,quantity='2',channel='bank')['id']
        pending,closed=make(),make();self.f.cmd(b,'p2p_step',id=closed,step='cancel')
        self.f.stop()
        def snapshot(db):
            return [db.execute('SELECT * FROM '+t+' ORDER BY rowid').fetchall() for t in ('wallets','p2p_orders','ads','movements','c2c_order_events','commands')]
        with closing(sqlite3.connect(self.f.db)) as db,db:
            before=snapshot(db)
            triggers=[x[0] for x in db.execute("SELECT name FROM sqlite_schema WHERE type='trigger' AND (name LIKE 'c2c_due_%' OR name LIKE 'c2c_cancel_mail_%')")]
            for name in triggers:db.execute('DROP TRIGGER '+name)
            db.executescript('DROP TABLE c2c_pending_deadlines;DROP TABLE c2c_cancel_notices;DROP TABLE c2c_cancellations;')
        self.f.start()
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(snapshot(db),before)
            self.assertEqual(db.execute('SELECT order_id,due_ms FROM c2c_pending_deadlines').fetchall(),[(pending,self.read(b,pending)['deadline']*1000)])
            self.assertEqual(db.execute('PRAGMA foreign_key_check').fetchall(),[])
        self.assertEqual(self.read(b,closed)['cancellations'],[])
        self.assertEqual(self.f.api('/p2p/me?c2c=paged',b)['cancellation']['buyer'],0)
        self.assertEqual(self.read(b,pending)['destination'],'escrow')
        self.f.cmd(b,'p2p_step',id=pending,step='cancel',cancelReason='buyer_payment',unpaid=True)
        self.assertEqual(self.read(b,pending)['destination'],'ad')
        self.assertEqual(self.audit()['summary']['mismatches'],0)
