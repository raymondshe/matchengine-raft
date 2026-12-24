"""Seller-supplied incoming records, release binding, private review and recovery."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from copy import copy
import socket
import sqlite3
from threading import Barrier
import uuid

from test_c2c_ads import AdHelpers
from test_c2c_payees import change, ref, save


@contextmanager
def second_service(f):
    peer=copy(f)
    with socket.socket() as s:
        s.bind(('127.0.0.1',0))
        port=s.getsockname()[1]
    peer.base='http://127.0.0.1:'+str(port)
    bind_key='EXCHANGE_SANDBOX_BIND' if f.sandbox else 'EXCHANGE_BIND'
    peer.env={**f.env,bind_key:'127.0.0.1:'+str(port)}
    peer.start()
    try: yield peer
    finally: peer.stop()


class Incoming(AdHelpers):
    def setUp(self):
        super().setUp()
        self.m,self.mid=self.merchant('incoming-shop')
        self.b,self.bid,_=self.user('incoming-buyer')
        self.oid_ad=self.ad(self.m,'7.01',rails=('bank','alipay','wechat'))

    def reserve(self,rail='bank',ad=None):
        return self.f.cmd(self.b,'p2p_order',ad=ad or self.oid_ad,quantity='2',channel=rail)['id']

    def paid(self,order,reference=None):
        fields={} if reference is None else dict(payerReference=reference)
        self.f.cmd(self.b,'p2p_step',id=order,step='paid',**fields)

    def body(self,order,reference='SHOP-A100',rail='bank',**fields):
        return {**dict(kind='c2c_record_incoming',id=order,revision=0,channel=rail,
            amount='14.02',reference=reference,received=self.read(self.m,order)['created'],
            checked=True,source='manual'),**fields}

    def submit(self,body,t=None,want=200,nonce=None):
        return self.f.api('/command',t or self.m,body,nonce or uuid.uuid4().hex,want)

    def undo(self,order,rev=1,why='wrong_entry',want=200):
        return self.f.cmd(self.m,'c2c_void_incoming',id=order,revision=rev,reason=why,want=want)

    def test_three_rails_bind_one_receipt_to_the_sellers_mail_and_exactly_one_release(self):
        from mail_code_fixture import set_marker, has_marker, letter as delivered_letter
        seller_marker='Mc7_31'
        set_marker(self.f,self.m,seller_marker)
        start=self.wallet(self.b)
        for rail in ('bank','wechat','alipay'):
            oid=self.reserve(rail);self.paid(oid,'bank-ref-12')
            body=self.body(oid,'ｂａｎｋ－ＲＥＦ－１２',rail,source='statement')
            nonce=uuid.uuid4().hex
            result=self.submit(body,nonce=nonce)
            self.assertEqual(self.submit(body,nonce=nonce),result)
            self.assertEqual(self.f.api('/c2c/operations/receipt',self.m,dict(action='record_incoming',target=oid),nonce)['item'],result)
            self.assertEqual(self.read(self.m,oid)['incoming']['active']['comparison'],'same')
            self.assertNotIn('reference',self.read(self.b,oid)['incoming']['active'])
            self.assertNotIn('reference',self.read(self.admin,oid)['incoming']['active'])
            release_nonce=uuid.uuid4().hex
            proof=self.f.release_proof(self.m,oid,release_nonce)
            has_marker(delivered_letter(self.f,proof['challenge']),seller_marker)
            letter=(self.f.path/'mailbox'/(proof['challenge']+'.eml')).read_text()
            self.assertIn('第 1 版',letter);self.assertNotIn('BANK-REF-12',letter)
            terms=self.f.api('/c2c/releases/challenge',self.m,dict(order=oid),release_nonce)
            self.assertEqual((terms['incomingRevision'],terms['incomingTail']),(1,'F-12'))
            self.f.cmd(self.m,'p2p_step',id=oid,step='release',verification=proof,nonce=release_nonce)
            self.assertTrue(self.read(self.b,oid)['incoming']['active']['usedForRelease'])
            self.undo(oid,want=422)
        self.assertEqual(self.wallet(self.b)-start,6)
        a=self.audit()['summary'];self.assertEqual((a['incomingRecords'],a['incomingReleases'],a['mismatches']),(3,3,0))

    def test_duplicate_in_two_processes_active_revision_and_reversed_receipts(self):
        orders=[self.reserve(),self.reserve()]
        for o in orders:self.paid(o)
        bodies=[self.body(o) for o in orders]
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:
            gate=Barrier(2)
            def post(pair):
                service,body=pair;gate.wait(4)
                return service.api('/command',self.m,body,uuid.uuid4().hex,(200,409))
            results=list(pool.map(post,zip((self.f,peer),bodies)))
        self.assertEqual(sum('revision' in r for r in results),1)
        winner=next(i for i,r in enumerate(results) if 'revision' in r);loser=1-winner
        self.undo(orders[winner],why='wrong_order')
        self.submit(bodies[loser])
        self.undo(orders[loser],why='reversed')
        self.submit({**bodies[winner],'revision':1},want=409)
        self.submit({**bodies[winner],'reference':'FRESH'},want=409)
        self.submit({**bodies[winner],'revision':1,'reference':'FRESH'})
        self.f.release(self.m,orders[winner])
        self.submit({**bodies[loser],'revision':1,'reference':'fresh'},want=409)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_corrections_supersede_prior_authorization_and_never_allow_downgrade(self):
        oid=self.reserve();self.paid(oid,'BUYER-99')
        nonce=uuid.uuid4().hex;proof=self.f.release_proof(self.m,oid,nonce)
        stale=lambda:self.f.cmd(self.m,'p2p_step',id=oid,step='release',verification=proof,nonce=nonce,want=422)
        self.submit(self.body(oid),want=422)
        self.submit(self.body(oid,checkedDifference=True))
        stale()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE c2c_release_challenges SET created=created-46 WHERE order_id=?',(oid,))
        nonce=uuid.uuid4().hex;proof=self.f.release_proof(self.m,oid,nonce)
        self.undo(oid);stale()
        self.f.api('/c2c/releases/challenge',self.m,dict(order=oid),uuid.uuid4().hex,422)
        self.submit(self.body(oid,'BUYER-99',revision=1))
        stale()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE c2c_release_challenges SET created=created-46 WHERE order_id=?',(oid,))
        self.f.release(self.m,oid)
        r=self.f.api('/c2c/orders/'+oid+'?limit=1',self.m)['incoming']
        self.assertEqual((r['active']['revision'],r['next'],r['active']['comparison']),(2,2,'same'))
        prev=self.f.api('/c2c/orders/'+oid+'?limit=1&incomingBefore=2',self.m)['incoming']
        self.assertEqual((prev['history'][0]['reason'],prev['active']['revision']),('wrong_entry',2))
        self.f.api('/c2c/orders/'+oid+'?incomingBefore=3',self.m,want=422)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_privacy_states_amount_time_and_assigned_support_only(self):
        oid=self.reserve();body=self.body(oid);self.submit(body,want=422)
        self.paid(oid)
        other,_,_=self.user('incoming-unrelated')
        for uid in (self.b,other,self.support,self.admin):self.submit(body,t=uid,want=404)
        self.f.api('/command',self.m,body,uuid.uuid4().hex,401,device='f'*64)
        for fields in (dict(amount='14.01'),dict(amount='14.021'),dict(received=body['received']-1),
            dict(received=body['received']+999),dict(checked=False),dict(channel='wechat'),dict(reference='ABC DEF'),
            dict(source='provider'),dict(reference='--'),dict(revision=-5)):
            self.submit({**body,**fields},want=422)
        self.submit(body)
        self.read(other,oid,404);self.read(self.support,oid,404)
        case=self.f.cmd(self.b,'p2p_step',id=oid,step='dispute',reason='隔离核对')
        self.f.cmd(self.support,'claim_ticket',id=case['ticket'])
        self.assertEqual(self.read(self.support,oid)['incoming']['active']['reference'],body['reference'])
        self.assertEqual(self.read(self.admin,oid)['incoming']['active']['reference'],body['reference'])
        self.f.cmd(self.support,'unclaim_ticket',id=case['ticket'])
        self.read(self.support,oid,404)
        self.f.stop();self.f.start()
        self.assertTrue(self.read(self.m,oid)['incoming']['writable'])
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_buyer_ad_uses_ordinary_seller_and_order_specific_saved_method(self):
        self.credit(self.b,20)
        ad=self.ad(self.m,'7.01',side='buy')
        method=save(self.f,self.b,change('bank',fields=dict(label='原收款账户',bank='测试银行',account='111100001234')))
        oid=self.f.cmd(self.b,'p2p_order',ad=ad,quantity='2',channel='bank',payee=ref(method))['id']
        self.f.cmd(self.m,'p2p_step',id=oid,step='paid')
        sale=self.read(self.b,oid)
        save(self.f,self.b,change('bank',action='edit',current=method,fields=dict(label='新账户',bank='测试银行',account='222200005678')))
        body=dict(kind='c2c_record_incoming',id=oid,revision=0,channel='bank',amount='14.02',reference='B10',received=sale['created'],source='manual',checked=True)
        self.submit(body,want=404);self.submit(body,t=self.b)
        self.f.release(self.b,oid)
        result=self.read(self.b,oid)['incoming']['active']
        self.assertEqual((result['payeeRevision'],result['usedForRelease']),(1,True))
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_atomic_rollback_on_release_stamp_and_audit_of_inconsistent_receipt(self):
        oid=self.reserve();self.paid(oid);self.submit(self.body(oid))
        nonce=uuid.uuid4().hex;proof=self.f.release_proof(self.m,oid,nonce)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("""CREATE TRIGGER fixture_stop_incoming BEFORE UPDATE OF release_event ON c2c_incoming
                BEGIN SELECT RAISE(ABORT,'fixture'); END""")
        self.f.cmd(self.m,'p2p_step',id=oid,step='release',verification=proof,nonce=nonce,want=500)
        r=self.read(self.b,oid);self.assertEqual((r['state'],r['movements'],r['incoming']['active']['usedForRelease']),('paid',[],False))
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('DROP TRIGGER fixture_stop_incoming')
        self.f.cmd(self.m,'p2p_step',id=oid,step='release',verification=proof,nonce=nonce)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DROP TRIGGER c2c_incoming_keep_details')
            db.execute('DROP TRIGGER c2c_incoming_finish_once')
            db.execute("UPDATE c2c_incoming SET amount=amount+1000000 WHERE order_id=?",(oid,))
        report=self.audit();self.assertEqual(report['summary']['incomingDifferences'],1)
        self.assertIn('incoming_payment',report['items'][0]['checks'])
        self.assertNotIn('SHOP-A100',str(report))

    def test_pending_origin_dispute_and_withdrawal_never_create_arrival_from_an_unpaid_order(self):
        oid=self.reserve()
        self.f.cmd(self.b,'p2p_step',id=oid,step='dispute',reason='付款前收款资料核对')
        self.assertFalse(self.read(self.m,oid)['incoming']['writable'])
        self.submit(self.body(oid),want=422)

    def test_recovery_copy_includes_record_and_order_and_guards_every_new_table(self):
        from test_ledger_recovery import command
        oid=self.reserve();self.paid(oid);self.submit(self.body(oid));self.f.release(self.m,oid)
        key=self.f.path/'recipient.agekey';dest=self.f.path/'checked-recovery'
        recipient=command(self.f,'ledger-recovery-key',key)['recipient']
        authority=command(self.f,'ledger-backup-authority')['authority']
        bundle=self.f.path/'with-incoming.age'
        command(self.f,'backup-ledger',recipient,bundle)
        result=command(self.f,'restore-ledger',bundle,authority,key,dest)
        self.assertEqual((result['state'],result['mismatches']),('review',0))
        with closing(sqlite3.connect(dest/'exchange.sqlite3')) as db:
            self.assertEqual(db.execute("""SELECT i.reference,e.action,e.order_id FROM c2c_incoming i
                JOIN c2c_order_events e ON e.seq=i.release_event""").fetchall(),[('SHOP-A100','release',oid)])
            self.assertEqual(db.execute("SELECT count(*) FROM sqlite_schema WHERE tbl_name='c2c_incoming' AND name GLOB 'ledger_write_guard_*'").fetchone(),(3,))
        self.assertEqual(self.audit()['summary']['incomingReleases'],1)

    def test_completed_staff_resolution_is_distinct_and_freezing_stops_new_merchant_entries(self):
        oid=self.reserve();self.paid(oid);body=self.body(oid)
        self.f.cmd(self.admin,'user_control',target=self.mid,field='frozen',value=True,reason='核对收款资料')
        self.submit(body,want=403)
        self.f.cmd(self.admin,'user_control',target=self.mid,field='frozen',value=False,reason='完成核对')
        self.submit(body)
        seq=self.f.api('/c2c/reviews?order='+oid,self.b)['items'][0]['seq']
        self.f.cmd(self.support,'c2c_review_room',review=seq,party='buyer')
        proposal=self.f.cmd(self.support,'bond_propose',review=seq,order=oid,quantity='0',disposition='resolve_release',reason='逐项核对到账')['id']
        self.f.cmd(self.admin,'bond_review',id=proposal,decision='approved',reason='独立复核')
        self.assertEqual(self.read(self.m,oid)['state'],'filled')
        self.assertFalse(self.read(self.m,oid)['incoming']['active']['usedForRelease'])
        self.assertEqual(self.audit()['summary']['incomingDifferences'],0)

    def test_independent_acknowledgement_detects_changed_reference_and_missing_history(self):
        oid=self.reserve();self.paid(oid)
        result=self.submit(self.body(oid));self.assertEqual(len(result['commitment']),64)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DROP TRIGGER c2c_incoming_keep_details')
            db.execute('DROP TRIGGER c2c_incoming_finish_once')
            db.execute("UPDATE c2c_incoming SET reference='ALTERED' WHERE order_id=?",(oid,))
        self.assertEqual(self.audit()['summary']['incomingDifferences'],1)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DROP TRIGGER c2c_incoming_keep_history')
            db.execute('DELETE FROM c2c_incoming WHERE order_id=?',(oid,))
        report=self.audit()
        self.assertEqual((report['summary']['incomingDifferences'],report['items'][0]['checks']),(1,['incoming_operation_orphan']))
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('DROP TABLE c2c_incoming')
        self.assertEqual(self.audit()['items'][0]['checks'],['incoming_history_missing'])

    def test_slow_email_is_invalidated_when_a_statement_arrives_during_delivery(self):
        import socketserver
        import threading
        from test_mail_transport import Relay, certificate
        oid=self.reserve();self.paid(oid)
        self.wait_for(lambda: self.read(self.m,oid)['releaseWait']['items'][0]['delivery']['state']=='sent')
        body=self.body(oid)
        f=self.f
        waiting,finish=threading.Event(),threading.Event()
        class Delayed(list):
            def append(self,message):
                super().append(message);waiting.set();finish.wait(8)
        original=f.env.copy()
        with socketserver.ThreadingTCPServer(('127.0.0.1',0),Relay) as server:
            server.daemon_threads=True;server.mode='implicit';server.messages=Delayed()
            server.received_plaintext=False;server.context=certificate(f.path)
            threading.Thread(target=server.serve_forever,daemon=True).start()
            try:
                f.stop()
                f.env={**original,'EXCHANGE_SMTP_HOST':'localhost','EXCHANGE_SMTP_TLS':'implicit',
                       'EXCHANGE_SMTP_PORT':str(server.server_address[1]),'EXCHANGE_MAIL_FROM':'escrow@integration.test',
                       'EXCHANGE_SMTP_CA_FILE':str(f.path/'root.crt')}
                f.start()
                with ThreadPoolExecutor(1) as pool:
                    issuing=pool.submit(f.api,'/c2c/releases/challenge',self.m,dict(order=oid),uuid.uuid4().hex,422)
                    try:
                        self.assertTrue(waiting.wait(5))
                        self.submit(body)
                        self.assertFalse(issuing.done())
                    finally:finish.set()
                    self.assertIn('重新核对',issuing.result()['error'])
                with closing(sqlite3.connect(f.db)) as db:
                    self.assertEqual(db.execute('SELECT status FROM c2c_release_challenges WHERE order_id=?',(oid,)).fetchall(),[('superseded',)])
                self.assertEqual(self.wallet(self.b),0)
            finally:
                finish.set();f.stop();f.env=original;f.start();server.shutdown()


class SandboxIncoming(AdHelpers):
    sandbox=True
    def test_sandbox_payment_requires_its_own_rail_receipt(self):
        m,_=self.merchant('test-incoming-shop')
        b,_,_=self.user('test-incoming-buyer');self.f.cmd(b,'sandbox_fund')
        ad=self.ad(m,'7')
        oid=self.f.cmd(b,'p2p_order',ad=ad,quantity='1',channel='bank')['id']
        self.f.cmd(b,'sandbox_pay',id=oid)
        r=self.read(m,oid);self.assertNotIn('incoming',r);self.assertTrue(r['payment']['reference'])
        self.f.cmd(m,'c2c_record_incoming',id=oid,revision=0,channel='bank',reference='A',
            amount='7',source='manual',received=r['created'],checked=True,want=422)
        self.f.release(m,oid);self.assertEqual(self.audit()['summary']['incomingRecords'],0)
