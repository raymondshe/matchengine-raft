"""Exercise both protected parties, the staff queue, recovery and the escrow ledger."""
import json
import socket
import socketserver
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier, Event, Lock, Thread
from email import policy
from email.parser import BytesParser

from fixture import Instance
from test_c2c_reviews import ReviewHelpers, restore_pre_negotiation_schema
from test_platform import PlatformCase
from test_mail_transport import Relay, certificate


class EscrowAppeals(ReviewHelpers):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f=Instance(sandbox=True).__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.admin=self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        self.support=self.f.api('/login',data=self.f.staff['客服坐席'])['token']
        self.m,self.mid,self.b,self.bid,self.ad=self.users()

    def receipt(self,order,t=None,params=''):
        return self.f.api('/c2c/orders/'+order+params,t or self.b)

    def dispute(self,t,order,**args):
        return self.f.cmd(t,'p2p_step',step='dispute',id=order,reason='仅本人与客服可见的转账说明',**args)

    def respond(self,t,order,seq,response,**args):
        return self.f.cmd(t,'c2c_appeal_reply',id=order,review=seq,response=response,**args)

    def undo(self,t,order,seq,restore='paid',**args):
        return self.f.cmd(t,'c2c_appeal_withdraw',id=order,review=seq,restore=restore,**args)

    def inbox(self,t):
        return self.f.api('/c2c/reviews?mine=attention',t)['items']

    def paid(self,rail='bank'):
        order=self.new(self.b,self.ad,channel=rail)
        self.f.cmd(self.b,'sandbox_pay',id=order)
        return order

    def test_all_rails_withdraw_restores_escrow_and_verified_seller_alone_settles(self):
        for rail in ('bank','wechat','alipay'):
            order=self.paid(rail)
            first=self.receipt(order);funds=self.money(self.m,self.b)
            filed=self.dispute(self.b,order,issue='release_delay')
            seq=filed['review'];d=self.detail(self.b,seq)
            self.assertTrue(d['canWithdraw'])
            self.assertEqual(d['review']['appeal']['stage'],'reply')
            self.assertTrue(598000 < d['review']['appeal']['replyDueMs']-d['serverTime'] <= 600000)
            self.assertEqual([r['seq'] for r in self.inbox(self.m)],[seq])
            self.assertTrue(self.me(self.m)['appealAttention'])
            self.assertNotIn('仅本人与客服可见',json.dumps(self.detail(self.m,seq),ensure_ascii=False))
            self.assertFalse(self.inbox(self.b))
            self.respond(self.b,order,seq,'agreed',want=422)
            self.undo(self.m,order,seq,want=422)
            nonce=uuid.uuid4().hex
            ack=self.respond(self.m,order,seq,'agreed',nonce=nonce)
            self.assertEqual(self.respond(self.m,order,seq,'agreed',nonce=nonce),ack)
            self.assertFalse(self.inbox(self.m))
            self.assertEqual(self.inbox(self.b)[0]['seq'],seq)
            result=self.f.api('/c2c/operations/receipt',self.m,{'action':'appeal_reply','target':order},nonce)
            self.assertEqual(result['item'],ack)
            self.f.stop();self.f.start()
            self.undo(self.b,order,seq,restore='pending',want=422)
            self.undo(self.b,order,seq)
            d=self.detail(self.b,seq)['review']
            self.assertEqual((d['state'],d['result'],d['appeal']['response']),('closed','appeal_withdrawn','agreed'))
            self.assertEqual(d['appeal']['reopenAtMs']-d['appeal']['withdrawnMs'],300000)
            resumed=self.receipt(order)
            self.assertEqual((resumed['state'],resumed['destination'],resumed['payment'],resumed['movements']),
                             ('paid','escrow',first['payment'],first['movements']))
            self.assertEqual(self.money(self.m,self.b),funds)
            self.assertEqual([(e['action'],e['review']) for e in resumed['events'][-2:]],[('dispute',seq),('appeal_withdrawn',seq)])
            self.dispute(self.b,order,want=422)
            self.f.cmd(self.m,'p2p_step',id=order,step='release',want=422)
            self.f.release(self.m,order)
            self.assertEqual(self.receipt(order)['destination'],'buyer')
            self.assertEqual(self.wallet(self.b),funds[-1]+Decimal(10))

    def test_reopened_case_has_own_role_scope_fresh_approval_and_independent_event_cursor(self):
        order=self.paid()
        old_nonce=uuid.uuid4().hex
        proof=self.f.release_proof(self.m,order,old_nonce)
        first=self.dispute(self.b,order)['review']
        self.undo(self.b,order,first)
        self.f.cmd(self.m,'p2p_step',step='release',id=order,verification=proof,nonce=old_nonce,want=422)
        second=self.dispute(self.m,order,issue='payment_missing')['review']
        self.assertNotEqual(first,second)
        self.assertFalse(self.inbox(self.m))
        self.assertEqual(self.inbox(self.b)[0]['seq'],second)
        self.respond(self.m,order,first,'agreed',want=422)
        self.f.cmd(self.admin,'p2p_step',id=order,step='resolve_release',reason='过期页面',want=422)
        self.f.cmd(self.admin,'p2p_step',id=order,review=first,step='resolve_release',reason='原案件',want=422)
        self.respond(self.b,order,second,'failed')
        self.undo(self.m,order,second,want=422)
        self.f.cmd(self.admin,'p2p_step',id=order,review=second,step='resolve_refund',reason='核对后原路退回')
        all_events=self.receipt(order)['events'];page=self.receipt(order,params='?limit=2')
        self.assertEqual(page['payment']['refund'] is not None,True)
        gathered=page['events']
        while page['nextEvent']:
            page=self.receipt(order,params='?limit=2&before='+page['nextEvent'])
            self.assertEqual(page['destination'],'ad')
            gathered=page['events']+gathered
        self.assertEqual(gathered,all_events)
        self.assertEqual([(e['review'],e['action']) for e in all_events[-4:]],[(first,'dispute'),(first,'appeal_withdrawn'),(second,'dispute'),(second,'resolve_refund')])
        other=self.new(self.b,self.ad)
        self.f.api('/c2c/orders/'+other+'?before='+all_events[-1]['seq'],self.b,want=422)

    def test_late_reply_after_restart_and_early_staff_handoff_never_move_funds(self):
        order=self.paid();seq=self.dispute(self.b,order)['review']
        funds=self.money(self.m,self.b);self.f.stop()
        deadline=int(time.time()*1000)-100
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('UPDATE c2c_reviews SET reply_due_ms=? WHERE seq=?',(deadline,seq))
        self.f.start()
        self.respond(self.m,order,seq,'agreed',want=422)
        self.assertEqual(self.inbox(self.m),[])
        self.assertEqual(self.f.api('/c2c/reviews?lane=staff',self.support)['items'][0]['seq'],seq)
        self.assertFalse(self.f.api('/c2c/reviews?lane=reply',self.support)['items'])
        a=self.detail(self.b,seq)['review']['appeal']
        self.assertEqual((a['stage'],a['handoff'],a['handoffMs']),('staff','timeout',deadline))
        self.undo(self.b,order,seq)
        next_seq=self.dispute(self.m,order)['review']
        room=self.chat(self.support,next_seq,'seller')
        self.assertTrue(room)
        self.assertEqual(self.detail(self.m,next_seq)['review']['appeal']['handoff'],'agent')
        self.assertEqual(self.money(self.m,self.b),funds)

    def test_deadline_restrictions_and_claim_keep_principal_locked(self):
        order=self.new(self.b,self.ad);receipt=self.receipt(order)
        seq=self.dispute(self.m,order,issue='payment_details')['review']
        self.undo(self.m,order,seq,restore='pending')
        self.assertEqual(self.receipt(order)['deadline'],receipt['deadline'])
        seq=self.dispute(self.b,order)['review']
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('UPDATE p2p_orders SET deadline=0 WHERE id=?',(order,))
        self.respond(self.m,order,seq,'agreed')
        self.assertFalse(self.detail(self.b,seq)['canWithdraw'])
        self.undo(self.b,order,seq,restore='pending',want=422)
        self.assertEqual(self.receipt(order)['destination'],'escrow')
        self.f.cmd(self.admin,'user_control',field='frozen',target=self.mid,value=True,reason='交易安全审核')
        self.f.cmd(self.admin,'user_control',field='frozen',target=self.mid,value=False,reason='恢复交易资格')
        self.assertEqual(self.detail(self.b,seq)['review']['appeal']['handoff'],'restriction')
        self.f.cmd(self.admin,'p2p_step',id=order,review=seq,step='resolve_refund',reason='未经独立核对',want=422)
        self.undo(self.b,order,seq,restore='pending',want=422)
        self.chat(self.support,seq,'buyer')
        claim=self.f.cmd(self.support,'bond_propose',review=seq,order=order,quantity='0',disposition='resolve_refund',reason='确认未付款')
        self.f.cmd(self.admin,'bond_review',id=claim['id'],decision='approved',reason='独立核对')
        self.assertEqual(self.receipt(order)['state'],'refunded')

    def test_concurrent_opposed_answers_and_device_protection(self):
        order=self.paid();seq=self.dispute(self.b,order)['review']
        self.f.api('/command',self.m,{'kind':'c2c_appeal_reply','id':order,'review':seq,'response':'agreed'},
                   uuid.uuid4().hex,401,device=uuid.uuid4().hex*2)
        outsider=self.user('appeal-outsider')[0]
        self.respond(outsider,order,seq,'failed',want=422)
        self.f.api('/c2c/reviews?lane=reply',self.b,want=403)
        self.assertFalse(self.inbox(outsider))
        self.assertFalse(self.me(outsider)['appealAttention'])
        gate=Barrier(8)
        def action(i):
            gate.wait(timeout=5)
            return self.respond(self.m,order,seq,'agreed' if i%2 else 'failed',want=(200,422))
        with ThreadPoolExecutor(8) as pool: results=list(pool.map(action,range(8)))
        self.assertEqual(sum('stage' in row for row in results),1)
        self.assertEqual(self.receipt(order)['state'],'disputed')

    def test_reappeal_boundary_and_original_nonce_abandonment(self):
        order=self.paid();first=self.dispute(self.b,order)['review']
        nonce=uuid.uuid4().hex
        body={'kind':'c2c_appeal_withdraw','id':order,'review':first,'restore':'paid'}
        operation={'action':'appeal_withdraw','target':order}
        self.assertEqual(self.f.api('/c2c/operations/abandon',self.b,operation,nonce)['status'],'abandoned')
        self.f.api('/command',self.b,body,nonce,want=422)
        self.assertEqual(self.receipt(order)['state'],'disputed')
        self.undo(self.b,order,first)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE c2c_reviews SET withdrawn_ms=? WHERE seq=?',(int(time.time()*1000)-300001,first))
        second=self.dispute(self.b,order)['review']
        self.assertNotEqual(first,second)
        self.f.cmd(self.b,'c2c_appeal_escalate',id=order,review=second)
        self.assertEqual(self.detail(self.b,second)['review']['appeal']['handoff'],'party')
        self.assertEqual(len(self.cases(self.b,order)),2)

    def test_pending_bond_compensation_must_be_accounted_for_before_withdrawal(self):
        order=self.paid();seq=self.dispute(self.b,order)['review']
        original=self.money(self.m,self.b)
        self.chat(self.support,seq,'buyer')
        claim=self.f.cmd(self.support,'bond_propose',order=order,review=seq,quantity='3',
                         disposition='resolve_release',reason='需核实实际少付金额')
        self.assertFalse(self.detail(self.b,seq)['canWithdraw'])
        self.undo(self.b,order,seq,want=422)
        self.assertEqual(self.receipt(order)['destination'],'escrow')
        self.f.cmd(self.admin,'bond_review',id=claim['id'],decision='rejected',reason='已核实足额到账')
        self.assertTrue(self.detail(self.b,seq)['canWithdraw'])
        self.undo(self.b,order,seq)
        self.assertEqual(self.money(self.m,self.b),original)
        self.assertEqual(self.f.api('/c2c/reconciliation',self.admin)['summary']['reserved'],'0')

    def test_contested_reply_and_withdrawal_can_have_only_one_effect(self):
        for rail in ('bank','alipay','wechat'):
            order=self.paid(rail);seq=self.dispute(self.b,order)['review']
            before=self.money(self.m,self.b)
            gate=Barrier(2)
            def run(action):
                gate.wait(timeout=5)
                if action=='failed':return self.respond(self.m,order,seq,'failed',want=(200,422))
                return self.undo(self.b,order,seq,want=(200,422))
            with ThreadPoolExecutor(2) as p:results=list(p.map(run,('failed','withdraw')))
            self.assertEqual(sum('stage' in row for row in results),1)
            review=self.detail(self.b,seq)['review']
            if review['state']=='open':
                self.assertEqual((review['appeal']['response'],self.receipt(order)['state']),('failed','disputed'))
                self.assertFalse(self.detail(self.b,seq)['canWithdraw'])
            else:
                self.assertEqual((review['result'],self.receipt(order)['state']),('appeal_withdrawn','paid'))
            self.assertEqual(self.money(self.m,self.b),before)
            if review['state']=='open':
                self.f.cmd(self.admin,'p2p_step',id=order,review=seq,step='resolve_release',reason='核对本轮已付测试订单')
            else:self.f.release(self.m,order)
        self.assertEqual(self.f.api('/c2c/reconciliation',self.admin)['summary']['mismatches'],0)

    def test_private_notification_survives_unknown_delivery_and_suppresses_superseded_tasks(self):
        order=self.paid()
        seq=self.dispute(self.b,order,issue='release_delay')['review']
        def notices(t):
            return self.detail(t,seq)['notices']
        self.wait_for(lambda:notices(self.m)[0]['state']=='sent')
        self.assertEqual((notices(self.m)[0]['party'],notices(self.m)[0]['transport']),('seller','local-mailbox'))
        self.assertEqual(notices(self.b),[])
        self.assertEqual(notices(self.support),[])
        self.assertEqual(len(notices(self.admin)),1)
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            key=db.execute("SELECT mail_id FROM c2c_appeal_notices WHERE review=?",(seq,)).fetchone()[0]
            db.execute("UPDATE c2c_appeal_notices SET state='sending',ready_ms=0,lease='prior',delivered_ms=NULL,transport=NULL WHERE review=?",(seq,))
        file=self.f.path/'mailbox'/(key+'.eml')
        raw=file.read_bytes();inode=file.stat().st_ino
        self.assertIn(order.encode(),raw)
        self.assertNotIn('仅本人与客服可见'.encode(),raw)
        self.assertNotIn('验证码'.encode(),raw)
        self.f.start()
        self.wait_for(lambda:notices(self.m)[0]['state']=='sent')
        self.assertEqual((file.read_bytes(),file.stat().st_ino),(raw,inode))
        self.assertEqual(notices(self.m)[0]['attempts'],2)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("CREATE TRIGGER delay_agreement_mail AFTER INSERT ON c2c_appeal_notices WHEN NEW.event='agreement' BEGIN UPDATE c2c_appeal_notices SET ready_ms=ready_ms+600000 WHERE seq=NEW.seq; END")
        self.respond(self.m,order,seq,'agreed')
        self.assertEqual(notices(self.b)[0]['state'],'queued')
        self.undo(self.b,order,seq)
        self.wait_for(lambda:any(n['event']=='withdrawn' and n['state']=='sent' for n in notices(self.m)))
        self.assertEqual(notices(self.b)[0]['state'],'obsolete')
        self.assertEqual(self.receipt(order)['destination'],'escrow')

    def test_offline_smtp_retries_after_restart_without_holding_escrow_writer(self):
        order=self.paid()
        ctx=certificate(self.f.path)
        with socket.socket() as unused:
            unused.bind(('127.0.0.1',0));port=unused.getsockname()[1]
        self.f.stop()
        self.f.env.update(EXCHANGE_SMTP_HOST='localhost',EXCHANGE_SMTP_PORT=str(port),EXCHANGE_SMTP_TLS='implicit',
                          EXCHANGE_SMTP_CA_FILE=str(self.f.path/'root.crt'),EXCHANGE_MAIL_FROM='orders@exchange.test')
        self.f.start();seq=self.dispute(self.b,order)['review']
        self.wait_for(lambda:any(n['attempts']>=1 and n['state']=='queued' for n in self.detail(self.m,seq)['notices']))
        self.move(self.b,'spot','1')
        self.assertEqual(self.receipt(order)['destination'],'escrow')
        self.f.stop()
        with socketserver.ThreadingTCPServer(('127.0.0.1',port),Relay) as relay:
            relay.context=ctx;relay.mode='implicit';relay.messages=[];relay.received_plaintext=False
            runner=Thread(target=relay.serve_forever,daemon=True);runner.start()
            try:
                self.f.start()
                self.wait_for(lambda:any(n['state']=='sent' for n in self.detail(self.m,seq)['notices']))
                attempt=self.detail(self.m,seq)['notices'][0]
                self.assertGreaterEqual(attempt['attempts'],2)
                self.assertEqual(attempt['transport'],'smtp')
                self.assertFalse(relay.received_plaintext)
                self.assertEqual(len(relay.messages),1)
                msg=BytesParser(policy=policy.default).parsebytes(relay.messages[0])
                self.assertIn(order,msg.get_content());self.assertIn('托管申诉 #'+seq,msg.get_content())
                self.assertEqual(str(msg['To']),self.f.api('/auth/security',self.m)['email'])
                self.assertNotIn('仅本人与客服可见',msg.get_content())
                self.assertTrue(str(msg['Message-ID']).endswith('@notify.exchange.invalid>'))
            finally:relay.shutdown();runner.join(4)

    def test_upgrade_preserves_legacy_case_without_inventing_deadline_then_reopens_safely(self):
        order=self.paid()
        first=self.dispute(self.b,order)['review']
        original=self.receipt(order);funds=self.money(self.m,self.b)
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            restore_pre_negotiation_schema(db)
        self.f.start()
        old=self.detail(self.b,first)
        self.assertEqual((old['review']['appeal']['stage'],old['review']['appeal']['replyDueMs'],old['notices']),('staff',None,[]))
        self.assertEqual((self.money(self.m,self.b),self.receipt(order)['payment']),(funds,original['payment']))
        self.undo(self.b,order,first)
        second=self.dispute(self.m,order)['review']
        self.assertNotEqual(first,second)
        self.f.stop();self.f.start()
        self.assertEqual(self.inbox(self.b)[0]['seq'],second)
        self.assertEqual(self.f.api('/c2c/reconciliation',self.admin)['summary']['appealDifferences'],0)

    def test_slow_smtp_connection_leaves_capacity_for_another_escrow_case(self):
        first,second=self.paid(),self.paid('wechat')
        self.wait_for(lambda: all(self.receipt(oid,self.m)['releaseWait']['items'][0]['delivery']['state']=='sent' for oid in (first,second)))
        entered,resume,claim=Event(),Event(),Lock()
        class BlockingFirst(Relay):
            def handle(handler):
                with claim:
                    first_connection=not entered.is_set()
                    if first_connection:entered.set()
                if first_connection:resume.wait(12)
                super().handle()
        with socketserver.ThreadingTCPServer(('127.0.0.1',0),BlockingFirst) as relay:
            relay.context=certificate(self.f.path);relay.mode='implicit';relay.messages=[];relay.received_plaintext=False
            task=Thread(target=relay.serve_forever,daemon=True);task.start()
            try:
                self.f.stop()
                self.f.env.update(EXCHANGE_SMTP_HOST='localhost',EXCHANGE_SMTP_PORT=str(relay.server_address[1]),EXCHANGE_SMTP_TLS='implicit',
                                  EXCHANGE_SMTP_CA_FILE=str(self.f.path/'root.crt'),EXCHANGE_MAIL_FROM='orders@exchange.test')
                self.f.start()
                one=self.dispute(self.b,first)['review']
                self.assertTrue(entered.wait(4))
                two=self.dispute(self.b,second)['review']
                self.wait_for(lambda:self.detail(self.m,two)['notices'][0]['state']=='sent',6)
                self.assertEqual(self.detail(self.m,one)['notices'][0]['state'],'sending')
                resume.set()
                self.wait_for(lambda:self.detail(self.m,one)['notices'][0]['state']=='sent')
                self.assertEqual(len(relay.messages),2)
                self.assertFalse(relay.received_plaintext)
                self.assertEqual({self.receipt(oid)['destination'] for oid in (first,second)},{'escrow'})
            finally:
                resume.set()
                self.f.stop()
                relay.shutdown();task.join(3)
                self.f.start()

    def test_audit_catches_disconnected_withdrawal_receipt_and_failed_write_rolls_back(self):
        order=self.paid();seq=self.dispute(self.b,order)['review']
        funds=self.money(self.m,self.b)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("CREATE TRIGGER stop_receipt BEFORE UPDATE OF action ON c2c_order_events WHEN NEW.action='appeal_withdrawn' BEGIN SELECT RAISE(ABORT,'fixture interrupted'); END")
        nonce=uuid.uuid4().hex
        self.undo(self.b,order,seq,nonce=nonce,want=500)
        self.assertEqual(self.receipt(order)['state'],'disputed')
        self.assertEqual(self.detail(self.b,seq)['review']['state'],'open')
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('DROP TRIGGER stop_receipt')
        self.undo(self.b,order,seq,nonce=nonce)
        self.assertEqual(self.money(self.m,self.b),funds)
        self.assertEqual(self.f.api('/c2c/reconciliation',self.admin)['summary']['mismatches'],0)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("UPDATE c2c_order_events SET settled_to='seller' WHERE appeal_review=? AND action='appeal_withdrawn'",(seq,))
        report=self.f.api('/c2c/reconciliation',self.admin)
        self.assertEqual(report['summary']['appealDifferences'],1)
        self.assertEqual(report['items'][0]['checks'],['appeal_escrow'])


class ExternalPaymentAppeals(PlatformCase):
    def test_manual_bank_payment_keeps_private_reference_and_settles_once(self):
        merchant,mid,_=self.user('manual-appeal-shop');buyer,bid,_=self.user('manual-appeal-buyer')
        self.credit(merchant,180)
        self.f.cmd(merchant,'merchant_apply')
        self.f.cmd(self.admin,'merchant_review',target=mid,required='100',decision='approved',reason='担保')
        self.f.cmd(merchant,'merchant_pledge',quantity='100')
        ad=self.f.cmd(merchant,'ad',side='sell',price='7.13',quantity='20',minimum='1',maximum='20',methods=['bank'],payAccounts={'bank':'本单收款说明'})['id']
        oid=self.f.cmd(buyer,'p2p_order',ad=ad,quantity='10',channel='bank')['id']
        self.f.cmd(buyer,'p2p_step',step='paid',id=oid,payerReference='isolated-bank-reference')
        seq=self.f.cmd(buyer,'p2p_step',step='dispute',id=oid,issue='release_delay',reason='核对本单')['review']
        self.f.cmd(merchant,'c2c_appeal_reply',id=oid,review=seq,response='agreed')
        self.f.cmd(buyer,'c2c_appeal_withdraw',id=oid,review=seq,restore='paid')
        self.f.release(merchant,oid)
        done=self.f.api('/c2c/orders/'+oid,buyer)
        self.assertIsNone(done['payment'])
        self.assertEqual((done['state'],done['destination'],done['fiat']),('filled','buyer','71.3'))
        self.assertEqual([e['reference'] for e in done['events'] if e['reference']],['isolated-bank-reference'])
        self.assertEqual(self.wallet(buyer),Decimal(10))
