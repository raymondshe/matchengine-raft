"""Merchant collateral, interrupted catalog closure, device-bound recovery and double-entry refunds."""
import hashlib
import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier

from test_c2c_ads import AdHelpers


class MerchantExits(AdHelpers):
    sandbox = True

    def record(self, token, reference, want=200):
        return self.f.api('/c2c/merchant/exits/'+reference,token,want=want)

    def lookup(self,token,nonce,end=False,want=200):
        return self.f.api('/c2c/merchant/exits/receipt',token,{'end':end},nonce,want=want)

    def profile(self,token):
        return self.f.api('/p2p/me?c2c=paged',token)

    def catalog(self,token,count=263):
        def publish(i):
            return self.f.cmd(token,'ad',side='sell' if i%2==0 else 'buy',status='paused' if i%7==0 else 'online',
                              price='7',quantity='.02',minimum='.01',maximum='.02',methods=['bank'])['id']
        with ThreadPoolExecutor(8) as pool:
            return list(pool.map(publish,range(count)))

    def reagree(self,m,owner):
        self.f.cmd(m,'merchant_apply')
        self.f.cmd(self.admin,'merchant_review',target=owner,decision='approved',required='100',reason='再次核定担保')
        self.f.cmd(m,'merchant_pledge',quantity='100')

    def test_small_exit_has_one_refund_and_inventory_receipt_for_owner_and_admin(self):
        m,owner=self.merchant('small-exit')
        b,_,_=self.user('settled-buyer');self.f.cmd(b,'sandbox_fund')
        sell=self.ad(m,'7.1',stock='30',high='10');q=self.preview(b)
        self.ad(m,'7.2',side='buy',stock='25')
        self.f.cmd(m,'ad',side='sell',status='paused',price='7',minimum='1',maximum='10',quantity='20',methods=['wechat'])
        order=self.place(b,q)['id']
        self.f.cmd(m,'merchant_exit',want=422)
        self.f.cmd(b,'sandbox_pay',id=order);self.f.release(m,order)
        nonce=uuid.uuid4().hex
        self.f.cmd(m,'merchant_exit',reason='金额已变化',expectedBond='99.99',want=409)
        self.assertEqual(self.wallet(m,'merchant_bond',field='held'),100)
        request=dict(reason='暂停经营',previousExit='',expectedBond='100',defer=True)
        paid=self.f.cmd(m,'merchant_exit',nonce=nonce,**request)
        ref=paid['reference']
        self.assertEqual((paid['status'],paid['returned'],paid['bondAtRequest'],paid['inventoryReleased'],paid['closedAds']),('done','100','100','20',3))
        self.assertEqual(self.lookup(m,nonce,True)['entry'],paid)
        self.assertEqual(self.lookup(b,nonce)['status'],'unknown')
        self.assertEqual(self.record(self.admin,ref),paid)
        self.f.api('/c2c/merchant/exits/'+ref,m,device='unrecognized-installation-00000000000000000000',want=401)
        for t in (b,self.support):self.record(t,ref,want=404)
        self.f.api('/c2c/merchant/exits?owner='+owner,b,want=404)
        self.assertEqual(self.profile(m)['bond']['exit'],paid)
        self.assertEqual(self.read(b,order)['state'],'filled')
        self.assertEqual(self.wallet(m),990)
        self.assertEqual(self.terms(m,sell)['status'],'closed')
        self.reagree(m,owner)
        self.f.cmd(m,'merchant_exit',previousExit='',defer=True,want=409)
        self.assertEqual(self.f.cmd(m,'merchant_exit',nonce=nonce,**request),paid)
        self.assertEqual(self.profile(m)['user']['merchant'],'approved')
        newer=self.f.cmd(m,'merchant_exit',previousExit=ref)
        page=self.f.api('/c2c/merchant/exits?limit=1&owner='+owner,self.admin)
        self.assertEqual((page['items'][0],page['next']),(newer,newer['reference']))
        self.assertEqual(self.f.api('/c2c/merchant/exits?before='+page['next'],m)['items'],[paid])
        self.f.api('/c2c/merchant/exits?before='+ref,b,want=422)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_after_sale_holds_collateral_even_before_staff_quotes_compensation(self):
        m,owner=self.merchant('case-hold')
        another,_=self.merchant('unrelated-shop')
        ad=self.ad(m,'7');order=self.f.cmd(another,'p2p_order',ad=ad,channel='bank',quantity='10')['id']
        self.f.cmd(another,'p2p_step',id=order,step='cancel')
        case=self.f.cmd(another,'c2c_after_sale',id=order,issue='paid_after_cancel',reason='原单付款核验')
        self.assertEqual(self.profile(m)['bond']['openAfterSales'],1)
        self.assertEqual(self.profile(another)['bond']['openAfterSales'],0)
        self.assertEqual(self.f.cmd(another,'merchant_exit')['returned'],'100')
        self.f.cmd(m,'merchant_exit',want=422)
        self.assertEqual(self.profile(m)['user']['merchant'],'approved')
        self.f.cmd(self.support,'claim_ticket',id=case['ticket'])
        claim=self.f.cmd(self.support,'bond_propose',order=order,review=case['review'],disposition='bond_only',quantity='7',reason='核验后提交')['id']
        self.f.cmd(self.admin,'bond_review',id=claim,decision='approved',reason='独立复核')
        self.assertEqual(self.profile(m)['bond']['openAfterSales'],0)
        receipt=self.f.cmd(m,'merchant_exit')
        self.assertEqual((receipt['bondAtRequest'],receipt['returned']),('93','93'))
        self.assertEqual(self.wallet(another),1007)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_large_exit_restarts_and_refunds_only_after_concurrent_case_and_freeze_resolve(self):
        m,owner=self.merchant('interrupted-exit');b,_,_=self.user('late-reporter');self.f.cmd(b,'sandbox_fund')
        ad=self.ad(m,'7',stock='20',high='20')
        order=self.f.cmd(b,'p2p_order',ad=ad,channel='bank',quantity='10')['id']
        self.f.cmd(b,'p2p_step',id=order,step='cancel')
        quote=self.preview(b)
        self.catalog(m)
        last=self.ad(m,'7.25',stock='30',high='20')
        total=self.wallet(m,field='held')
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("CREATE TRIGGER interrupt_refund BEFORE INSERT ON c2c_ad_changes WHEN NEW.action='exit' AND NEW.ad='"+last+"' BEGIN SELECT RAISE(ABORT,'isolated interrupted batch'); END")
        nonce=uuid.uuid4().hex;body={'reason':'退回保证金','defer':True,'previousExit':''}
        pick=self.f.cmd(m,'merchant_exit',nonce=nonce,**body)
        ref=pick['reference']
        self.assertEqual((pick['status'],pick['returned']),('closing',None))
        self.wait_for(lambda:self.record(m,ref)['closedAds']==256,6)
        self.assertEqual(self.profile(m)['user']['merchant'],'none')
        self.assertEqual(self.wallet(m,'merchant_bond',field='held'),100)
        self.f.cmd(m,'merchant_apply',want=422)
        self.f.cmd(m,'merchant_pledge',quantity='100',want=422)
        self.f.cmd(b,'p2p_order',ad=last,quantity='1',channel='bank',want=422)
        self.place(b,quote,want=409)
        self.assertIsNone(self.preview(b));self.assertEqual(self.market()['items'],[])
        self.assertEqual(self.lookup(m,nonce)['entry']['closedAds'],256)
        self.assertEqual(self.audit()['summary']['mismatches'],0)
        case=self.f.cmd(b,'c2c_after_sale',id=order,issue='other',reason='清点期间收款争议')
        self.f.stop();self.f.start()
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('DROP TRIGGER interrupt_refund')
        self.wait_for(lambda:self.record(m,ref)['status']=='held',6)
        held=self.record(m,ref)
        self.assertEqual((held['hold'],held['closedAds'],Decimal(held['inventoryReleased'])),('after_sale',265,total))
        self.assertEqual((self.wallet(m),self.wallet(m,'merchant_bond',field='held')),(900,100))
        self.assertIsNone(self.f.cmd(m,'merchant_exit',nonce=nonce,**body)['returned'])
        self.assertEqual(self.audit()['summary']['mismatches'],0)
        self.f.cmd(self.admin,'user_control',target=owner,field='frozen',value=True,reason='资金复核')
        self.f.cmd(self.support,'claim_ticket',id=case['ticket'])
        claim=self.f.cmd(self.support,'bond_propose',order=order,review=case['review'],disposition='bond_only',quantity='7',reason='核定赔付')['id']
        self.f.cmd(self.admin,'bond_review',id=claim,decision='approved',reason='二人审核')
        self.wait_for(lambda:self.record(m,ref)['hold']=='account',6)
        self.assertEqual(self.wallet(m,'merchant_bond',field='held'),93)
        self.f.stop();self.f.start()
        self.f.cmd(self.admin,'user_control',target=owner,field='frozen',value=False,reason='复核通过')
        self.wait_for(lambda:self.record(m,ref)['status']=='done',6)
        final=self.lookup(m,nonce,True)['entry']
        self.assertEqual((final['returned'],final['bondAtRequest'],final['closedAds']),('93','100',265))
        self.assertEqual((self.wallet(m),self.wallet(b),self.wallet(m,'merchant_bond',field='held')),(993,1007,0))
        self.assertEqual(self.f.cmd(m,'merchant_exit',nonce=nonce,**body),final)
        self.reagree(m,owner)
        self.assertEqual(self.record(m,ref),final)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT COUNT(*) FROM movements WHERE ref=?",(ref,)).fetchone(),(2,))
            self.assertEqual(db.execute("SELECT COUNT(*) FROM c2c_exit_batches WHERE exit_id=?",(ref,)).fetchone(),(3,))
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_simultaneous_requests_and_idempotency_fence_never_double_return(self):
        m,_=self.merchant('parallel-exit')
        n=uuid.uuid4().hex
        self.assertEqual(self.lookup(m,n)['status'],'unknown')
        self.assertEqual(self.lookup(m,n,True)['status'],'ended')
        self.f.cmd(m,'merchant_exit',nonce=n,want=422)
        self.lookup(self.admin,n,want=422)
        self.f.api('/c2c/merchant/exits/receipt',None,{},n,want=401)
        gate=Barrier(8)
        def go(i):
            gate.wait(timeout=5)
            return self.f.cmd(m,'merchant_exit',nonce=uuid.uuid4().hex,reason='归集',want=(200,422))
        with ThreadPoolExecutor(8) as pool:results=list(pool.map(go,range(8)))
        refs=[r['reference'] for r in results if 'reference' in r]
        self.assertEqual(len(refs),1)
        self.assertEqual(self.record(m,refs[0])['returned'],'100')
        self.assertEqual(self.wallet(m),1000)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_older_receipt_and_unfunded_application_are_safe_across_reapplication(self):
        m,owner,_=self.user('no-bond');self.f.cmd(m,'merchant_apply')
        nonce=uuid.uuid4().hex
        legacy={'reference':str(uuid.uuid4()),'returned':'0'}
        sig=hashlib.sha256(b'{"kind":"merchant_exit"}').hexdigest()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('INSERT INTO commands VALUES(?,?,?,?)',(owner,nonce,sig,json.dumps(legacy)))
        self.assertEqual(self.lookup(m,nonce,True)['entry'],legacy)
        self.assertEqual(self.f.cmd(m,'merchant_exit',nonce=nonce),legacy)
        self.assertEqual(self.profile(m)['user']['merchant'],'pending')
        r=self.f.cmd(m,'merchant_exit',reason='撤回申请')
        self.assertEqual((r['status'],r['returned'],r['closedAds']),('done','0',0))
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_reconciliation_checks_original_bond_and_catalog_batches_independently(self):
        m,_=self.merchant('audited-exit');self.ad(m,'7')
        ref=self.f.cmd(m,'merchant_exit')['reference']
        self.assertEqual(self.audit()['summary']['exitDifferences'],0)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE c2c_merchant_exits SET inventory=inventory+100,posted=posted+100 WHERE id=?',(ref,))
        report=self.audit()
        self.assertEqual(report['summary']['exitDifferences'],1)
        self.assertTrue(any(r.get('reference')==ref and 'exit_journal' in r['checks'] for r in report['items']))

    def test_existing_open_after_sale_is_indexed_on_upgrade_without_rewriting_the_order(self):
        m,owner=self.merchant('existing-review');buyer,_,_=self.user('existing-buyer')
        ad=self.ad(m,'7.15')
        oid=self.f.cmd(buyer,'p2p_order',ad=ad,quantity='2',channel='bank')['id']
        self.f.cmd(buyer,'p2p_step',id=oid,step='cancel')
        case=self.f.cmd(buyer,'c2c_after_sale',id=oid,issue='paid_after_cancel',reason='升级前已在处理')
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            previous=db.execute('SELECT * FROM p2p_orders WHERE id=?',(oid,)).fetchone()
            db.executescript('''
              DROP TRIGGER c2c_open_merchant_case; DROP TRIGGER c2c_close_merchant_case;
              DROP TRIGGER c2c_exit_account_change; DROP TRIGGER c2c_exit_resolved_claim; DROP TRIGGER c2c_exit_new_claim;
              DROP TABLE c2c_open_after_sales; DROP TABLE c2c_exit_batches; DROP TABLE c2c_merchant_exits;
            ''')
        self.f.start()
        self.assertEqual(self.profile(m)['bond']['openAfterSales'],1)
        self.f.cmd(m,'merchant_exit',want=422)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT * FROM p2p_orders WHERE id=?',(oid,)).fetchone(),previous)
            self.assertEqual(db.execute('SELECT review,owner FROM c2c_open_after_sales').fetchall(),[(int(case['review']),owner)])
        self.f.cmd(self.support,'claim_ticket',id=case['ticket'])
        self.f.cmd(self.support,'c2c_review_close',review=case['review'],reason='双方确认结案')
        self.assertEqual(self.f.cmd(m,'merchant_exit')['returned'],'100')
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_device_rotated_during_synchronous_exit_cannot_receive_a_later_private_receipt(self):
        from test_email_security import new_device
        token,owner,credentials=self.user('rotating-refund')
        self.f.cmd(token,'sandbox_fund');self.reagree(token,owner)
        device=new_device()
        proof=self.f.email_proof('device',credentials,device)
        # Legacy buy advertisements own no sell inventory. Enroll them the way an upgraded ledger would.
        total=10000
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.executemany("INSERT INTO ads VALUES(?,?,'buy',700000000,100000000,100000000,100000000,'银行卡','',1,1000)",
                           [(uuid.uuid4().hex,owner) for _ in range(total)])
        nonce=uuid.uuid4().hex
        with ThreadPoolExecutor(1) as pool:
            submit=pool.submit(self.f.cmd,token,'merchant_exit',nonce=nonce,want=401)
            with closing(sqlite3.connect(self.f.db)) as db:
                end=time.monotonic()+5
                while not db.execute('SELECT 1 FROM c2c_merchant_exits WHERE owner=?',(owner,)).fetchone():
                    self.assertLess(time.monotonic(),end)
                    time.sleep(.005)
            fresh=self.f.api('/login',data={**credentials,**proof},device=device)['token']
            submit.result(timeout=12)
        self.lookup(token,nonce,want=401)
        posted=self.f.api('/c2c/merchant/exits/receipt',fresh,{},nonce,device=device)['entry']
        self.assertEqual((posted['closedAds'],posted['returned'],posted['inventoryReleased']),(total,'100','0'))
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_refund_window_survives_reconfiguration_and_pays_exactly_once_after_expiry(self):
        self.f.stop();self.f.env['EXCHANGE_C2C_BOND_HOLD_SECONDS']='3';self.f.start()
        m,owner=self.merchant('timed-refund')
        self.ad(m,'7.13',stock='40')
        self.assertEqual(self.profile(m)['bond']['refundHoldSeconds'],3)
        self.f.cmd(m,'merchant_exit',expectedHoldSeconds=0,defer=True,want=409)
        r=self.f.cmd(m,'merchant_exit',expectedBond='100',expectedHoldSeconds=3,defer=True,reason='定时退保')
        self.assertEqual((r['status'],r['hold'],r['returned'],r['inventoryReleased']),('held','window',None,'40'))
        self.assertEqual(r['earliestRefundMs']-r['requestedMs'],3000)
        self.assertEqual((self.wallet(m),self.wallet(m,'merchant_bond',field='held')),(900,100))
        self.f.stop();self.f.env['EXCHANGE_C2C_BOND_HOLD_SECONDS']='50';self.f.start()
        live=self.record(m,r['reference'])
        self.assertEqual(live['earliestRefundMs'],r['earliestRefundMs'])
        self.f.cmd(m,'merchant_apply',want=422)
        self.wait_for(lambda:self.record(m,r['reference'])['status']=='done',8)
        final=self.record(m,r['reference'])
        self.assertGreaterEqual(final['finishedMs'],r['earliestRefundMs'])
        self.assertEqual((self.wallet(m),final['returned']),(1000,'100'))
        self.f.cmd(m,'merchant_apply')
        unfunded=self.f.cmd(m,'merchant_exit',defer=True,expectedHoldSeconds=50)
        self.assertEqual((unfunded['status'],unfunded['earliestRefundMs']),('done',unfunded['requestedMs']))
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_dispute_first_reported_in_protection_window_keeps_bond_past_deadline(self):
        self.f.stop();self.f.env['EXCHANGE_C2C_BOND_HOLD_SECONDS']='3';self.f.start()
        m,_=self.merchant('post-exit-case');b,_,_=self.user('late-chargeback')
        ad=self.ad(m,'7');oid=self.f.cmd(b,'p2p_order',ad=ad,quantity='10',channel='bank')['id']
        self.f.cmd(b,'p2p_step',id=oid,step='cancel')
        nonce=uuid.uuid4().hex
        started=self.f.cmd(m,'merchant_exit',nonce=nonce,defer=True)
        ref=started['reference']
        self.assertEqual(started['hold'],'window')
        self.assertEqual(self.terms(m,ad)['status'],'closed')
        case=self.f.cmd(b,'c2c_after_sale',id=oid,issue='paid_after_cancel',reason='停业后对账发现付款')
        self.wait_for(lambda:self.record(m,ref)['hold']=='after_sale',5)
        self.f.cmd(self.support,'claim_ticket',id=case['ticket'])
        claim=self.f.cmd(self.support,'bond_propose',order=oid,review=case['review'],disposition='bond_only',quantity='7',reason='已查验')['id']
        self.wait_for(lambda:self.record(m,ref)['hold']=='claim',5)
        self.wait_for(lambda:int(time.time()*1000)>started['earliestRefundMs']+450,6)
        self.assertEqual((self.wallet(m,'merchant_bond',field='held'),self.record(m,ref)['returned']),(100,None))
        self.f.cmd(self.admin,'bond_review',id=claim,decision='approved',reason='独立复核后赔付')
        self.wait_for(lambda:self.record(m,ref)['status']=='done',5)
        final=self.lookup(m,nonce)['entry']
        self.assertEqual((final['returned'],self.wallet(b),self.wallet(m)),('93',7,993))
        self.assertGreaterEqual(final['finishedMs'],final['earliestRefundMs'])
        self.assertEqual(self.audit()['summary']['mismatches'],0)
