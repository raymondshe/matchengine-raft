"""Order-specific release verification, public/private receipts and escrow accounting."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import json
import sqlite3
from threading import Barrier
import time
import uuid

from test_platform import PlatformCase
from test_c2c_reviews import ReviewHelpers


class ReleaseReceipts(ReviewHelpers):
    def setUp(self):
        self.m,self.mid,self.b,self.bid,self.ad=self.users()

    def read(self, user, order, want=200):
        return self.f.api('/c2c/orders/'+order,user,want=want)

    def prepare(self, q='10', channel='bank'):
        order=self.new(self.b,self.ad,q,channel)
        self.f.cmd(self.b,'sandbox_pay',id=order)
        nonce=uuid.uuid4().hex
        return order,nonce,self.f.release_proof(self.m,order,nonce)

    def release(self,order,nonce,proof,want=200,token=None,device=None):
        return self.f.api('/command',token or self.m,dict(kind='p2p_step',step='release',id=order,verification=proof),nonce,want,device)

    def recovery(self, user, nonce, action, target, *, close=False, want=200):
        return self.f.api('/c2c/operations/'+('abandon' if close else 'receipt'),
            user,dict(action=action,target=target),nonce,want)

    def test_all_rails_require_current_seller_and_exact_operation_then_record_one_settlement(self):
        other=self.user('receipt-outsider')[0]
        for rail in ('bank','wechat','alipay'):
            order,nonce,proof=self.prepare(channel=rail)
            self.release(order,nonce,{},422)
            self.release(order,uuid.uuid4().hex,proof,422)
            self.release(order,nonce,proof,422,self.b)
            self.f.api('/c2c/releases/challenge',other,dict(order=order),nonce,422)
            second=self.f.api('/c2c/releases/challenge',self.m,dict(order=order),nonce)
            self.assertEqual(second['challenge'],proof['challenge'])
            self.assertNotIn('code',second)
            self.assertNotIn(self.f.api('/auth/security',self.m)['email'],str(second))
            self.assertEqual(self.recovery(self.m,nonce,'release',order)['status'],'missing')
            before=self.wallet(self.b)
            with ThreadPoolExecutor(4) as pool:
                answers=list(pool.map(lambda _:self.release(order,nonce,proof),range(4)))
            self.assertTrue(all(a==answers[0] for a in answers))
            # A lost acknowledgement can be read without storing the email code.
            self.assertEqual(self.recovery(self.m,nonce,'release',order)['item'],answers[0])
            self.assertEqual(self.release(order,nonce,{}),answers[0])
            self.assertEqual(self.wallet(self.b),before+10)
            r=self.read(self.b,order)
            self.assertEqual([e['action'] for e in r['events']],['create','testpay','release'])
            self.assertEqual([e['actor'] for e in r['events']],['buyer','buyer','seller'])
            self.assertEqual((r['destination'],r['price'],r['quantity'],r['fiat'],r['payinfo'],r['legacy']),
                             ('buyer','7','10','70','',False))
            self.assertTrue(r['sandbox'] and r['payment']['reference'])
            self.assertEqual([(m['role'],m['free'],m['held']) for m in r['movements']],
                             [('seller','0','-10'),('buyer','10','0')])
            self.assertFalse(any('after' in key for m in r['movements'] for key in m))
            self.read(other,order,404);self.read(self.support,order,404)
            self.assertEqual(self.read(self.admin,order)['role'],'staff')
            self.assertEqual(self.recovery(self.b,nonce,'release',order)['status'],'missing')
            self.recovery(self.m,nonce,'cancel',order,want=422)
        self.assertEqual(self.f.api('/c2c/reconciliation',self.admin)['summary']['mismatches'],0)

    def test_attempts_resends_and_expiry_survive_restart_without_unlocking_escrow(self):
        order,nonce,proof=self.prepare()
        second=self.new(self.b,self.ad)
        self.f.cmd(self.b,'sandbox_pay',id=second)
        self.release(second,nonce,proof,422)
        wrong={**proof,'code':'00000000' if proof['code']!='00000000' else '11111111'}
        for _ in range(3):self.release(order,nonce,wrong,422)
        self.f.stop();self.f.start()
        for _ in range(2):self.release(order,nonce,wrong,422)
        self.release(order,nonce,proof,422)
        self.assertEqual(self.read(self.m,order)['state'],'paid')
        with closing(sqlite3.connect(self.f.db)) as db, db:
            self.assertEqual(db.execute('SELECT attempts FROM c2c_release_challenges WHERE id=?',(proof['challenge'],)).fetchone(),(5,))
            db.execute('UPDATE c2c_release_challenges SET created=created-50 WHERE id=?',(proof['challenge'],))
        newer=self.f.release_proof(self.m,order,nonce)
        self.assertNotEqual(newer['challenge'],proof['challenge'])
        self.release(order,nonce,proof,422)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute('UPDATE c2c_release_challenges SET expires=?,created=created-50 WHERE id=?',(int(time.time())-1,newer['challenge']))
        self.release(order,nonce,newer,422)
        latest=self.f.release_proof(self.m,order,nonce)
        self.release(order,nonce,latest)
        self.assertEqual(self.read(self.m,second)['destination'],'escrow')
        self.assertEqual(self.f.api('/c2c/reconciliation',self.admin)['summary']['mismatches'],0)

    def test_every_fiat_cent_checked_before_sandbox_debit_and_in_reconciliation(self):
        f=self.f
        order=self.new(self.b,self.ad,'11.123456','bank')
        before=self.read(self.b,order)
        def adjust(delta):
            with closing(sqlite3.connect(f.db)) as db,db:
                db.execute('UPDATE p2p_orders SET fiat=fiat+? WHERE id=?',(delta,order))
        adjust(1000000)
        try:
            f.cmd(self.b,'sandbox_pay',id=order,want=422)
            self.assertEqual(self.read(self.b,order)['state'],'pending')
            self.assertIsNone(self.read(self.b,order)['payment'])
            audit=f.api('/c2c/reconciliation',self.admin)
            self.assertEqual(audit['summary']['fiatAmountDifferences'],1)
            self.assertTrue(any(r.get('order')==order and 'fiat_amount' in r['checks'] for r in audit['items']))
        finally:
            adjust(-1000000)
        f.cmd(self.b,'sandbox_pay',id=order)
        self.assertEqual(self.read(self.b,order)['fiat'],before['fiat'])
        f.release(self.m,order)
        self.assertEqual(f.api('/c2c/reconciliation',self.admin)['summary']['fiatAmountDifferences'],0)

    def test_failed_delivery_and_changed_terms_preserve_the_previous_valid_authorization(self):
        order,nonce,proof=self.prepare()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE c2c_release_challenges SET created=created-50 WHERE id=?',(proof['challenge'],))
        # Withhold the fixture's delivery directory to exercise a real transport failure.
        mailbox=self.f.path/'mailbox';away=self.f.path/'paused-pickup'
        mailbox.rename(away)
        try:self.f.api('/c2c/releases/challenge',self.m,{'order':order},nonce,want=503)
        finally:away.rename(mailbox)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            self.assertEqual(db.execute('SELECT status FROM c2c_release_challenges WHERE id=?',(proof['challenge'],)).fetchone(),('ready',))
            db.execute("UPDATE p2p_orders SET fiat=fiat+1000000 WHERE id=?",(order,))
        try:self.release(order,nonce,proof,422)
        finally:
            with closing(sqlite3.connect(self.f.db)) as db,db:db.execute("UPDATE p2p_orders SET fiat=fiat-1000000 WHERE id=?",(order,))
        self.release(order,nonce,proof)
        self.assertEqual(self.read(self.m,order)['destination'],'buyer')

    def test_recovery_of_pre_upgrade_checkout_checks_original_terms_and_books_no_new_order(self):
        body=dict(kind='p2p_order',ad=self.ad,channel='bank',quantity='10')
        nonce=uuid.uuid4().hex
        ack=self.f.api('/command',self.b,body,nonce)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DELETE FROM c2c_operations WHERE uid=? AND nonce=?',(self.bid,nonce))
        fields=dict(action='create',target=self.ad)
        self.assertEqual(self.f.api('/c2c/operations/receipt',self.b,fields,nonce)['status'],'needs_terms')
        self.f.api('/c2c/operations/abandon',self.b,{**fields,'intent':{**body,'quantity':'20'}},nonce,want=422)
        historic=self.f.api('/c2c/operations/receipt',self.b,{**fields,'intent':body},nonce)
        self.assertEqual((historic['historical'],historic['status'],historic['item']),(True,'posted',ack))
        self.assertEqual(self.f.api('/command',self.b,body,nonce),ack)
        recovered=self.f.api('/c2c/operations/receipt',self.b,fields,nonce)
        self.assertEqual((recovered['historical'],recovered['item']),(True,ack))
        self.assertEqual(len(self.f.api('/c2c/orders',self.b)['items']),1)

    def test_partial_settlement_failure_rolls_back_authorization_event_and_both_wallet_writes(self):
        order,nonce,proof=self.prepare()
        before=self.money(self.m,self.b)
        # Fail only the second side of this fixture's transfer, after authorization consumption.
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('CREATE TABLE fixture_escrow_failure(ref TEXT PRIMARY KEY)')
            db.execute('INSERT INTO fixture_escrow_failure VALUES(?)',(order,))
            db.execute("""CREATE TRIGGER fixture_fail_credit BEFORE INSERT ON movements WHEN NEW.reason='C2C 买币到账'
               AND NEW.ref IN (SELECT ref FROM fixture_escrow_failure)
               BEGIN SELECT RAISE(ABORT,'fixture settlement interruption'); END""")
        try:
            self.release(order,nonce,proof,500)
            self.assertEqual(self.money(self.m,self.b),before)
            r=self.read(self.b,order)
            self.assertEqual((r['state'],r['destination'],r['movements']),('paid','escrow',[]))
            self.assertEqual(self.recovery(self.m,nonce,'release',order)['status'],'missing')
            with closing(sqlite3.connect(self.f.db)) as db:
                self.assertEqual(db.execute('SELECT status FROM c2c_release_challenges WHERE id=?',(proof['challenge'],)).fetchone(),('ready',))
        finally:
            with closing(sqlite3.connect(self.f.db)) as db,db:
                db.execute('DROP TRIGGER fixture_fail_credit');db.execute('DROP TABLE fixture_escrow_failure')
        self.release(order,nonce,proof)
        self.assertEqual(len(self.read(self.b,order)['movements']),2)

    def test_tls_delivery_allows_concurrent_dispute_and_rechecks_escrow_after_mail_arrives(self):
        from email import policy
        from email.parser import BytesParser
        import socketserver
        import threading
        import shutil
        from test_mail_transport import Relay,certificate
        if not shutil.which('openssl'):self.skipTest('isolated SMTP receiver requires openssl')
        order=self.new(self.b,self.ad);self.f.cmd(self.b,'sandbox_pay',id=order)
        self.wait_for(lambda: self.read(self.m,order)['releaseWait']['items'][0]['delivery']['state']=='sent')
        entered,proceed=threading.Event(),threading.Event()
        class HoldReceipt(list):
            def append(self,message):
                super().append(message);entered.set();proceed.wait(7)
        f=self.f;original=f.env.copy()
        with socketserver.ThreadingTCPServer(('127.0.0.1',0),Relay) as relay:
            relay.daemon_threads=True;relay.mode='implicit';relay.messages=HoldReceipt()
            relay.received_plaintext=False;relay.context=certificate(f.path)
            threading.Thread(target=relay.serve_forever,daemon=True).start()
            try:
                f.stop()
                f.env={**original,'EXCHANGE_SMTP_HOST':'localhost','EXCHANGE_SMTP_TLS':'implicit','EXCHANGE_SMTP_PORT':str(relay.server_address[1]),
                       'EXCHANGE_MAIL_FROM':'escrow@integration.test','EXCHANGE_SMTP_CA_FILE':str(f.path/'root.crt')}
                f.start()
                with ThreadPoolExecutor(1) as pool:
                    challenge=pool.submit(f.api,'/c2c/releases/challenge',self.m,{'order':order},uuid.uuid4().hex,422)
                    try:
                        self.assertTrue(entered.wait(4))
                        # The dispute is committed while SMTP is still waiting on its acknowledgement.
                        f.cmd(self.b,'p2p_step',id=order,step='dispute',reason='付款核对')
                        self.assertFalse(challenge.done())
                        self.assertEqual(self.read(self.b,order)['state'],'disputed')
                    finally:proceed.set()
                    self.assertIn('不可放币',challenge.result()['error'])
                mail=BytesParser(policy=policy.default).parsebytes(relay.messages[0])
                self.assertIn('C2C 放币确认',mail['Subject']);self.assertIn(order,mail.get_content())
                self.assertIn('70 CNY',mail.get_content());self.assertFalse(relay.received_plaintext)
                with closing(sqlite3.connect(f.db)) as db:
                    self.assertEqual(db.execute("SELECT status FROM c2c_release_challenges WHERE order_id=?",(order,)).fetchall(),[('superseded',)])
            finally:
                proceed.set();f.stop();f.env=original;f.start();relay.shutdown()

    def test_changed_session_or_account_restriction_invalidates_previously_delivered_code(self):
        t,uid,creds=self.user('customer-selling')
        self.f.cmd(t,'sandbox_fund')
        ad=self.f.cmd(self.m,'ad',side='buy',quantity='25',minimum='1',maximum='25',price='7',methods=['alipay'])['id']
        order=self.f.cmd(t,'p2p_order',ad=ad,quantity='10',channel='alipay')['id']
        self.f.cmd(self.m,'sandbox_pay',id=order)
        nonce=uuid.uuid4().hex
        proof=self.f.release_proof(t,order,nonce)
        device=uuid.uuid4().hex+uuid.uuid4().hex
        login=self.f.email_proof('device',creds,device)
        fresh=self.f.api('/login',data={**creds,**login},device=device)['token']
        self.release(order,nonce,proof,401,t)
        self.release(order,nonce,proof,422,fresh,device)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE c2c_release_challenges SET created=created-50 WHERE id=?',(proof['challenge'],))
        valid=self.f.release_proof(fresh,order,nonce,device)
        self.f.cmd(self.admin,'user_control',target=self.mid,field='frozen',value=True,reason='测试保留托管')
        self.release(order,nonce,valid,422,fresh,device)
        r=self.f.api('/c2c/orders/'+order,fresh,device=device)
        self.assertEqual((r['state'],r['destination'],r['events'][-1]['action']),('disputed','escrow','restriction'))
        self.assertEqual(self.f.api('/c2c/reconciliation',self.admin)['summary']['mismatches'],0)

    def test_closing_unknown_result_serializes_with_late_order_and_late_authorized_release(self):
        nonce=uuid.uuid4().hex
        body=dict(ad=self.ad,quantity='2',channel='bank')
        gate=Barrier(2)
        def place():
            gate.wait()
            return self.f.cmd(self.b,'p2p_order',nonce=nonce,want=(200,422),**body)
        def close():
            gate.wait()
            return self.recovery(self.b,nonce,'create',self.ad,close=True)
        with ThreadPoolExecutor(2) as pool:
            a,b=pool.submit(place),pool.submit(close)
            ack,closed=a.result(),b.result()
        latest=self.recovery(self.b,nonce,'create',self.ad)
        self.assertEqual(latest,closed)
        rows=self.f.api('/c2c/orders',self.b)['items']
        if latest['status']=='posted':
            self.assertEqual((latest['order'],len(rows)),(ack['id'],1))
        else:
            self.assertEqual((latest['status'],len(rows)),('abandoned',0))
            self.f.cmd(self.b,'p2p_order',nonce=nonce,want=422,**body)
        o,n,proof=self.prepare()
        closed=self.recovery(self.m,n,'release',o,close=True)
        self.assertEqual(closed['status'],'abandoned')
        self.release(o,n,proof,422)
        self.assertEqual(self.read(self.b,o)['state'],'paid')
        self.recovery(self.b,uuid.uuid4().hex,'release',o,close=True,want=422)
        self.assertEqual(self.f.api('/c2c/reconciliation',self.admin)['summary']['mismatches'],0)

    def test_ad_inventory_refund_seller_refund_and_automatic_expiry_are_distinguished(self):
        o=self.new(self.b,self.ad)
        self.f.cmd(self.b,'p2p_step',id=o,step='cancel')
        self.assertEqual((self.read(self.b,o)['destination'],self.read(self.b,o)['movements']),('ad',[]))
        idle=self.new(self.b,self.ad)
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('UPDATE p2p_orders SET deadline=? WHERE id=?',(int(time.time())-3,idle))
        self.wait_for(lambda:self.read(self.m,idle)['state']=='expired')
        self.assertEqual(self.read(self.b,idle)['events'][-1]['action'],'expiry')
        o=self.new(self.b,self.ad)
        self.f.cmd(self.m,'unlist',id=self.ad)
        self.f.cmd(self.b,'p2p_step',id=o,step='cancel')
        result=self.read(self.m,o)
        self.assertEqual((result['destination'],result['movements'][0]['free'],result['movements'][0]['held']),('seller','10','-10'))
        self.assertEqual(self.f.api('/c2c/reconciliation',self.admin)['summary']['mismatches'],0)

    def test_adjudicated_refund_returns_test_cash_and_has_claimed_support_visibility(self):
        order=self.new(self.b,self.ad)
        payment=self.f.cmd(self.b,'sandbox_pay',id=order)
        case=self.f.cmd(self.b,'p2p_step',id=order,step='dispute',reason='核对到账回执')
        self.read(self.support,order,404)
        self.f.cmd(self.support,'claim_ticket',id=case['ticket'])
        self.assertEqual(self.read(self.support,order)['role'],'staff')
        self.f.cmd(self.admin,'p2p_step',id=order,step='resolve_refund',reason='原路退回')
        summary=self.read(self.b,order)
        self.assertEqual((summary['destination'],summary['payment']['reference'],summary['events'][-1]['actor']),
                         ('ad',payment['reference'],'staff'))
        self.assertTrue(summary['payment']['refund'])
        self.assertEqual(summary['events'][-1]['action'],'resolve_refund')


class OfflineOrderReceipt(PlatformCase):
    def test_private_transfer_reference_and_historical_records_only_show_known_events(self):
        m,mid,_=self.user('notice-merchant')
        b,_,_=self.user('notice-buyer')
        self.credit(m,400);self.f.cmd(m,'merchant_apply')
        self.f.cmd(self.admin,'merchant_review',target=mid,decision='approved',required='50',reason='担保审核')
        self.f.cmd(m,'merchant_pledge',quantity='50')
        ad=self.f.cmd(m,'ad',side='sell',quantity='80',minimum='5',maximum='60',price='7.13',
                      methods=['bank'],payAccounts={'bank':'private receiver fixture'})['id']
        op=uuid.uuid4().hex
        ack=self.f.cmd(b,'p2p_order',ad=ad,quantity='12.345',channel='bank',nonce=op)
        order=ack['id']; detail=lambda user:self.f.api('/c2c/orders/'+order,user)
        self.assertEqual((detail(b)['price'],detail(b)['fiat'],detail(m)['payinfo']),('7.13','88.02','private receiver fixture'))
        self.assertEqual(detail(self.admin)['payinfo'],'')
        manual='fixture-bank-reference-123'
        self.f.cmd(b,'p2p_step',id=order,step='paid',payerReference=manual)
        self.assertEqual(detail(m)['events'][-1]['reference'],manual)
        self.assertIsNone(detail(self.admin)['events'][-1]['reference'])
        self.assertIsNone(detail(m)['payment'])
        self.f.release(m,order)
        self.assertTrue(all(e['at']>10**12 for e in detail(b)['events']))
        self.assertEqual(self.wallet(b),Decimal('12.345'))
        # An existing order can have ledger entries and no event log from before the upgrade.
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DELETE FROM c2c_order_events WHERE order_id=?',(order,))
        self.f.stop();self.f.start()
        old=detail(b)
        self.assertTrue(old['legacy']);self.assertEqual(old['events'],[])
        self.assertEqual((old['destination'],old['price'],len(old['movements'])),('buyer','7.13',2))
        self.assertNotIn(manual,json.dumps(self.f.api('/c2c/market')))
