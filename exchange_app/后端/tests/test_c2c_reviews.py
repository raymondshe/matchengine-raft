"""Escrow restrictions, closed-order recovery and private receipts against disposable Rust services."""
import base64
import json
import sqlite3
import struct
import subprocess
import uuid
import zlib
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from http.client import HTTPConnection
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

from fixture import BIN
from test_platform import PlatformCase


def restore_pre_negotiation_schema(db):
    """Build the previous release's schema in a disposable upgrade fixture."""
    # SQLite rewrites dependent views and foreign keys when this fixture renames
    # merchant_claims. These objects did not exist in the source release.
    for table in ('c2c_excess_bond_claims','c2c_overpayments'):
        if db.execute("SELECT 1 FROM sqlite_schema WHERE name=? AND type='table'",(table,)).fetchone():
            assert db.execute('SELECT count(*) FROM '+table).fetchone()==(0,)
    newer=db.execute("""SELECT type,name FROM sqlite_schema WHERE type IN('trigger','index','view')
        AND (name GLOB 'c2c_overpayment_*' OR name GLOB 'c2c_excess_*' OR name='c2c_pending_excess')""").fetchall()
    for kind,name in newer:
        db.execute('DROP '+kind+' '+name)
    db.execute('DROP TABLE IF EXISTS c2c_excess_bond_claims')
    db.execute('DROP TABLE IF EXISTS c2c_overpayments')
    assert db.execute('SELECT count(*) FROM c2c_fast_holds').fetchone()==(0,)
    db.execute('DROP VIEW IF EXISTS c2c_fast_covered_reviews')
    for kind,name in db.execute("SELECT type,name FROM sqlite_schema WHERE name GLOB 'c2c_fast_*' AND type IN ('trigger','index')").fetchall():
        db.execute('DROP '+kind+' '+name)
    db.execute('DROP TABLE c2c_fast_cases')
    db.execute('DROP TABLE c2c_fast_holds')
    additions=db.execute("SELECT type,name FROM sqlite_schema WHERE name LIKE 'c2c_appeal_%' AND type IN ('trigger','index')").fetchall()
    for kind,name in additions:
        db.execute('DROP '+kind+' '+name)
    db.execute('DROP TABLE c2c_appeal_notices')
    db.execute('ALTER TABLE c2c_order_events DROP COLUMN appeal_review')
    for col in ('appeal_stage','respondent','reply_due_ms','appeal_reply','replied_ms','handoff','handoff_ms','withdrawn_ms'):
        db.execute('ALTER TABLE c2c_reviews DROP COLUMN '+col)
    db.execute("CREATE UNIQUE INDEX c2c_original_escrow ON c2c_reviews(order_id) WHERE phase='escrow'")


def receipt_png(value=60, note=b'integration-private-metadata'):
    def chunk(k, data):
        return struct.pack('>I',len(data)) + k + data + struct.pack('>I',zlib.crc32(k+data)&0xffffffff)
    row=b'\x00'+bytes([value,142,200])*16
    return (b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',struct.pack('>IIBBBBB',16,12,8,2,0,0,0))+
            chunk(b'tEXt',b'Comment\0'+note)+chunk(b'IDAT',zlib.compress(row*12))+chunk(b'IEND',b''))


class ReviewHelpers(PlatformCase):
    sandbox=True
    def users(self):
        m,mid,_=self.user('review-shop');b,bid,_=self.user('review-buyer')
        for t in [m,b]:self.f.cmd(t,'sandbox_fund')
        self.f.cmd(m,'merchant_apply')
        self.f.cmd(self.admin,'merchant_review',target=mid,required='100',decision='approved',reason='联调担保')
        self.f.cmd(m,'merchant_pledge',quantity='100')
        ad=self.f.cmd(m,'ad',side='sell',price='7',minimum='1',maximum='50',quantity='80',methods=['alipay','bank','wechat'])['id']
        return m,mid,b,bid,ad

    def new(self,b,ad,qty='10',channel='bank'):
        return self.f.cmd(b,'p2p_order',ad=ad,quantity=qty,channel=channel)['id']
    def cases(self,t,order):
        return self.f.api('/c2c/reviews?order='+order,t)['items']
    def detail(self,t,seq):
        return self.f.api('/c2c/reviews/'+seq,t)
    def money(self,m,b):
        return (self.wallet(m),self.wallet(m,field='held'),self.wallet(m,'merchant_bond',field='held'),self.wallet(b))
    def chat(self,t,seq,party='buyer'):
        return self.f.cmd(t,'c2c_review_room',review=seq,party=party)['ticket']
    def upload(self,t,seq,data,expect=200,device=None,mime='application/octet-stream',signed_image=None):
        path='/c2c/reviews/'+seq+'/evidence'
        headers=self.f.request_headers(path,'POST',data if signed_image is None else signed_image,t,device=device)
        req=Request(self.f.base+'/api'+path,headers={**headers,'Content-Type':mime},data=data)
        try:response=urlopen(req,timeout=8)
        except HTTPError as err:response=err
        with response:
            self.assertEqual(response.status,expect)
            return json.load(response)


class ReviewFlows(ReviewHelpers):
    def test_switching_verified_device_during_receipt_upload_revokes_the_previous_installation(self):
        m,mid,_,_,ad=self.users()
        old,bid,credentials=self.user('switch-with-receipt')
        self.f.cmd(old,'sandbox_fund')
        order=self.new(old,ad)
        self.f.cmd(old,'p2p_step',id=order,step='cancel')
        seq=self.f.cmd(old,'c2c_after_sale',id=order,issue='paid_after_cancel',reason='换机前提交')['review']
        replacement=uuid.uuid4().hex+uuid.uuid4().hex
        proof=self.f.email_proof('device',credentials,replacement)
        path='/c2c/reviews/'+seq+'/evidence'
        png=receipt_png()
        endpoint=urlsplit(self.f.base)
        with closing(HTTPConnection(endpoint.hostname,endpoint.port,timeout=8)) as upload:
            upload.putrequest('POST','/api'+path)
            headers=self.f.request_headers(path,'POST',png,old)
            for key,value in {**headers,'Content-Type':'application/octet-stream','Content-Length':str(len(png))}.items():
                upload.putheader(key,value)
            upload.endheaders(png[:32])
            new=self.f.api('/login',data={**credentials,**proof},device=replacement)['token']
            upload.send(png[32:])
            with upload.getresponse() as response:
                self.assertEqual(response.status,401)
        self.assertEqual(self.f.api('/c2c/reviews/'+seq,new,device=replacement)['evidence'],[])
        self.upload(old,seq,png,401)
        item=self.upload(new,seq,png,device=replacement)
        self.assertEqual(self.f.api(path+'/'+item['id'],new,device=replacement)['mime'],'image/jpeg')

    def test_native_file_upload_and_binary_retry_share_one_private_receipt(self):
        m,mid,b,bid,ad=self.users()
        order=self.new(b,ad)
        self.f.cmd(b,'p2p_step',id=order,step='cancel')
        seq=self.f.cmd(b,'c2c_after_sale',id=order,issue='paid_after_cancel',reason='相册凭证')['review']
        tiny=receipt_png()
        private=b'disposable-test-'*165_000
        chunk=b'qaTa'+private
        # A valid optional PNG chunk makes the transport body larger than the framework default.
        png=tiny[:33]+struct.pack('>I',len(private))+chunk+struct.pack('>I',zlib.crc32(chunk)&0xffffffff)+tiny[33:]
        boundary='Receipt-'+uuid.uuid4().hex
        mime='multipart/form-data; boundary='+boundary
        def form(*parts):
            body=b''
            for name,payload in parts:
                body+=('--'+boundary+'\r\nContent-Disposition: form-data; name="'+name+'"; filename="proof.png"\r\nContent-Type: image/png\r\n\r\n').encode()+payload+b'\r\n'
            return body+('--'+boundary+'--\r\n').encode()
        multipart=form(('receipt',png))
        self.assertGreater(len(multipart),2*1024*1024)
        self.upload(b,seq,form(('receipt',tiny)),401,device=uuid.uuid4().hex,mime=mime,signed_image=tiny)
        first=self.upload(b,seq,multipart,mime=mime,signed_image=png)
        self.assertEqual(self.upload(b,seq,png)['id'],first['id'])
        self.assertEqual(self.upload(b,seq,form(('receipt',tiny)),mime=mime)['id'],first['id'])
        self.upload(b,seq,form(('receipt',tiny),('receipt',tiny)),422,mime=mime)
        self.upload(b,seq,form(('different',tiny)),422,mime=mime)
        self.upload(b,seq,form(('receipt',b'a'*(4*1024*1024+1))),422,mime=mime)
        self.assertEqual(len(self.detail(b,seq)['evidence']),1)
        image=self.f.api('/c2c/reviews/'+seq+'/evidence/'+first['id'],b)
        self.assertEqual(image['mime'],'image/jpeg')
        self.assertNotIn(b'disposable-test-',base64.b64decode(image['base64']))

    def test_restricted_paid_order_and_pending_hold_require_independent_settlement(self):
        m,mid,b,bid,ad=self.users()
        paid=self.new(b,ad,'10','wechat');unpaid=self.new(b,ad,'7','alipay')
        ref=self.f.cmd(b,'sandbox_pay',id=paid)['reference']
        self.f.cmd(self.admin,'user_control',target=mid,field='frozen',value=True,reason='订单审核测试')
        self.assertEqual(self.wallet(m,field='held'),17)
        escrow=self.cases(b,paid)[0];other=self.cases(m,unpaid)[0];seq=escrow['seq']
        self.assertEqual((escrow['phase'],escrow['originState'],escrow['orderState'],escrow['paymentReference']),('escrow','paid','disputed',ref))
        self.assertEqual(other['originState'],'pending')
        self.assertTrue(escrow['restricted'])
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE p2p_orders SET deadline=0 WHERE id IN (?,?)',(paid,unpaid))
        self.f.stop();self.f.start()
        self.f.cmd(b,'sandbox_pay',id=unpaid,want=422)
        self.f.cmd(b,'p2p_step',id=unpaid,step='cancel',want=422)
        self.f.cmd(m,'p2p_step',id=paid,step='release',want=403)
        self.f.cmd(self.admin,'p2p_step',id=paid,step='resolve_release',reason='单人操作',want=422)
        self.f.cmd(self.admin,'user_control',target=mid,field='frozen',value=False,reason='恢复访问')
        self.f.cmd(self.admin,'p2p_step',id=paid,step='resolve_refund',reason='解冻后仍需复核',want=422)
        page=self.f.api('/c2c/reviews?phase=escrow&state=open&limit=1',self.support)
        self.assertEqual(int(page['items'][0]['seq']),max(int(seq),int(other['seq'])))
        next_page=self.f.api('/c2c/reviews?phase=escrow&state=open&limit=1&before='+str(page['next']),self.support)
        self.assertEqual(int(next_page['items'][0]['seq']),min(int(seq),int(other['seq'])))
        self.f.api('/c2c/reviews?phase=escrow',b,want=403)
        self.chat(self.support,seq)
        first=self.f.cmd(self.support,'bond_propose',order=paid,review=seq,quantity='0',disposition='resolve_release',reason='核对微信回执')['id']
        self.f.cmd(self.support,'bond_review',id=first,decision='approved',reason='本人',want=403)
        nonce=uuid.uuid4().hex
        with ThreadPoolExecutor(5) as pool:
            approvals=list(pool.map(lambda _:self.f.cmd(self.admin,'bond_review',id=first,decision='approved',reason='核对完毕',nonce=nonce),range(5)))
        self.assertTrue(all(a['state']=='approved' for a in approvals))
        self.assertEqual(self.detail(b,seq)['review']['result'],'resolve_release')
        self.assertEqual(self.wallet(b),1010)
        self.assertEqual(self.wallet(m,'merchant_bond',field='held'),100)
        self.f.cmd(self.admin,'user_control',target=bid,field='banned',value=True,reason='隔离核对')
        self.chat(self.support,other['seq'],'seller')
        vote=self.f.cmd(self.support,'bond_propose',order=unpaid,review=other['seq'],quantity='0',disposition='resolve_release',reason='验证无付款回执')['id']
        self.f.cmd(self.admin,'bond_review',id=vote,decision='approved',reason='缺回执',want=422)
        self.assertEqual(self.wallet(m,field='held'),7)
        self.assertEqual(self.detail(self.admin,other['seq'])['review']['claim']['state'],'pending')
        self.f.cmd(self.admin,'bond_review',id=vote,decision='rejected',reason='无付款记录')
        back=self.f.cmd(self.support,'bond_propose',order=unpaid,review=other['seq'],quantity='0',disposition='resolve_refund',reason='退回卖方')['id']
        self.f.cmd(self.admin,'bond_review',id=back,decision='approved',reason='复核完毕')
        self.assertEqual(self.wallet(m,field='held'),0)
        self.assertEqual(self.cases(m,unpaid)[0]['orderState'],'refunded')
        self.assertFalse(self.f.api('/c2c/reviews?phase=escrow&state=open',self.support)['items'])

    def test_closed_order_evidence_acl_and_compensation_never_settles_principal_twice(self):
        m,mid,b,bid,ad=self.users();other=self.user('review-other')[0]
        order=self.new(b,ad,'10','bank')
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE p2p_orders SET deadline=0 WHERE id=?',(order,))
        res=self.f.cmd(b,'c2c_after_sale',id=order,issue='paid_after_cancel',reason='买方私有附言')
        seq=res['review'];room=res['ticket']
        self.assertEqual((self.cases(b,order)[0]['orderState'],self.detail(b,seq)['party']),('expired','buyer'))
        self.f.api('/tickets/'+room+'/messages',m,want=422)
        self.f.api('/c2c/reviews/'+seq,other,want=422)
        self.f.cmd(other,'c2c_after_sale',id=order,issue='other',reason='越权测试',want=422)
        data=receipt_png()
        doc=self.upload(b,seq,data)
        self.assertEqual(self.upload(b,seq,data)['id'],doc['id'])
        self.upload(other,seq,data,422);self.upload(b,seq,data,401,uuid.uuid4().hex*2)
        self.assertEqual(self.detail(m,seq)['evidence'],[])
        self.assertEqual(self.detail(self.support,seq)['evidence'],[])
        private=self.f.api('/tickets/'+room+'/messages',self.support)
        self.assertTrue(private['needsClaim']);self.assertEqual(private['messages'],[])
        self.assertNotIn('买方私有附言',json.dumps(self.f.api('/tickets',self.support),ensure_ascii=False))
        url='/c2c/reviews/'+seq+'/evidence/'+doc['id']
        self.f.api(url,m,want=422);self.f.api(url,self.support,want=422)
        self.assertEqual(self.chat(self.support,seq),room)
        self.assertIn('买方私有附言',json.dumps(self.f.api('/tickets/'+room+'/messages',self.support),ensure_ascii=False))
        jpeg=base64.b64decode(self.f.api(url,self.support)['base64'],validate=True)
        self.assertTrue(jpeg.startswith(b'\xff\xd8'));self.assertNotIn(b'integration-private-metadata',jpeg)
        self.assertEqual((doc['width'],doc['height']),(16,12))
        self.f.cmd(self.support,'unclaim_ticket',id=room);self.f.api(url,self.support,want=422)
        self.chat(self.support,seq);self.assertEqual(self.f.api('/c2c/messages?order='+order,m)['writable'],True)
        for i in range(5):self.upload(b,seq,receipt_png(80+i*9))
        self.upload(b,seq,receipt_png(220),422);self.upload(b,seq,data)
        old=self.money(m,b)
        claim=self.f.cmd(self.support,'bond_propose',order=order,review=seq,disposition='bond_only',quantity='7',reason='独立核对材料')['id']
        self.f.cmd(m,'merchant_exit',want=422)
        self.f.cmd(self.admin,'c2c_review_close',review=seq,reason='待复核',want=422)
        self.f.cmd(self.admin,'bond_review',id=claim,decision='approved',reason='私有复核意见')
        self.assertEqual(self.money(m,b),(old[0],old[1],old[2]-7,old[3]+7))
        result=self.detail(b,seq)['review'];self.assertEqual((result['state'],result['result'],result['orderState']),('closed','bond_paid','expired'))
        self.assertNotIn('私有复核意见',result['conclusion'])
        self.assertFalse(self.f.api('/c2c/messages?order='+order,b)['writable'])
        self.upload(b,seq,data,422);self.assertEqual(self.f.api(url,b)['id'],doc['id'])
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT remaining FROM ads WHERE id=?',(ad,)).fetchone()[0],80*10**8)
            self.assertIsNone(db.execute('SELECT 1 FROM sandbox_receipts WHERE order_id=?',(order,)).fetchone())
        s2=self.f.cmd(b,'c2c_after_sale',id=order,issue='other',reason='另一个问题')['review']
        self.chat(self.support,s2)
        self.f.cmd(self.support,'bond_propose',order=order,review=s2,disposition='bond_only',quantity='3',reason='同一订单不能二次赔付',want=422)
        self.f.cmd(self.support,'c2c_review_close',review=s2,reason='已核对历史赔付')
        self.f.stop();self.f.start();self.assertEqual(len(self.cases(m,order)),2)
        self.assertEqual(self.f.api(url,b)['id'],doc['id'])

    def test_bilateral_agreement_bound_to_exact_terms_preserves_fiat_and_crypto(self):
        m,mid,b,bid,ad=self.users();oid=self.new(b,ad,'5','alipay')
        self.f.cmd(b,'sandbox_pay',id=oid);self.f.release(m,oid)
        seq=self.f.cmd(m,'c2c_after_sale',id=oid,issue='not_received',reason='请查看支付回执')['review']
        b_room=self.chat(b,seq);m_room=self.chat(m,seq)
        self.assertNotEqual(b_room,m_room);self.f.api('/tickets/'+m_room+'/messages',b,want=422)
        self.f.cmd(self.admin,'message',id=b_room,body='请核对回执')
        self.f.cmd(m,'c2c_agreement',review=seq,terms='双方核对回执')
        old=self.detail(b,seq)['review']['agreement']['id']
        self.f.cmd(m,'c2c_accept_agreement',review=seq,agreement=old,want=422)
        self.f.cmd(b,'c2c_withdraw_agreement',review=seq,agreement=old,want=422)
        self.f.cmd(m,'c2c_withdraw_agreement',review=seq,agreement=old)
        self.f.cmd(m,'c2c_agreement',review=seq,terms='双方确认到账 35 元')
        new=self.detail(b,seq)['review']['agreement']['id']
        self.f.cmd(b,'c2c_accept_agreement',review=seq,agreement=old,want=422)
        before=self.money(m,b);rails=self.me(b)['sandbox']['accounts']
        with ThreadPoolExecutor(3) as pool:
            outcomes=list(pool.map(lambda _:self.f.cmd(b,'c2c_accept_agreement',review=seq,agreement=new,want=(200,422)),range(3)))
        self.assertEqual(sum('review' in r for r in outcomes),1)
        self.assertEqual(self.money(m,b),before);self.assertEqual(self.me(b)['sandbox']['accounts'],rails)
        final=self.detail(m,seq)['review'];self.assertEqual((final['result'],final['orderState'],final['conclusion']),('agreement','filled','双方确认到账 35 元'))
        closed=self.f.api('/tickets/'+b_room+'/messages',b)
        self.assertEqual(closed['state'],'closed')
        self.assertNotIn('serviceQuality',closed)

    def test_batch_restriction_of_existing_dispute_does_not_replace_original_thread(self):
        m,mid,b,bid,ad=self.users();oid=self.new(b,ad)
        ticket=self.f.cmd(b,'p2p_step',id=oid,step='dispute',reason='请核实账户')['ticket']
        seq=self.cases(b,oid)[0]['seq']
        self.f.cmd(self.admin,'user_control',target=bid,field='frozen',value=True,reason='支付核验')
        self.f.cmd(self.admin,'user_control',target=mid,field='banned',value=True,reason='暂停接单')
        self.assertEqual(self.chat(b,seq),ticket)
        self.assertEqual(len(self.cases(b,oid)),1)
        self.assertEqual(self.detail(b,seq)['review']['originState'],'pending')
        self.assertTrue(self.detail(b,seq)['review']['restricted'])
        self.f.cmd(self.admin,'p2p_step',id=oid,step='resolve_refund',reason='需独立复核',want=422)
        self.chat(self.admin,seq,'seller')
        self.f.cmd(self.admin,'bond_propose',order=oid,review=seq,quantity='0',disposition='resolve_refund',reason='缺另一位管理员',want=422)
        self.chat(self.support,seq,'buyer')
        c=self.f.cmd(self.support,'bond_propose',order=oid,review=seq,quantity='0',disposition='resolve_refund',reason='退款')['id']
        self.f.cmd(self.admin,'bond_review',id=c,decision='approved',reason='核实')
        self.assertEqual(self.detail(b,seq)['review']['orderState'],'refunded')


class LegacyReviewUpgrade(ReviewHelpers):
    def test_legacy_open_appeals_and_reserved_claim_survive_schema_upgrade(self):
        m,mid,b,bid,ad=self.users()
        oid=self.new(b,ad);pending=self.new(b,ad,'3','alipay')
        self.f.cmd(b,'sandbox_pay',id=oid)
        ticket=self.f.cmd(b,'p2p_step',id=oid,step='dispute',reason='升级前的核对记录')['ticket']
        self.f.cmd(self.support,'claim_ticket',id=ticket)
        proposal=self.f.cmd(self.support,'bond_propose',order=oid,disposition='resolve_release',quantity='2',reason='旧版保证金核验')['id']
        before=self.money(m,b)
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            restore_pre_negotiation_schema(db)
            db.executescript("""
              DROP VIEW c2c_available_merchants;
              DROP VIEW bonded_merchants;
              ALTER TABLE merchant_claims RENAME TO saved_claims;
              CREATE TABLE merchant_claims(
                id TEXT PRIMARY KEY,order_id TEXT NOT NULL REFERENCES p2p_orders,merchant TEXT NOT NULL REFERENCES users,
                beneficiary TEXT NOT NULL REFERENCES users,amount INTEGER NOT NULL CHECK(typeof(amount)='integer' AND amount>0),
                disposition TEXT NOT NULL CHECK(disposition IN ('resolve_release','resolve_refund')),proposed_by TEXT NOT NULL REFERENCES users,
                reason TEXT NOT NULL,created INTEGER NOT NULL,state TEXT NOT NULL DEFAULT 'pending',reviewed_by TEXT,review_reason TEXT,reviewed INTEGER);
              INSERT INTO merchant_claims SELECT id,order_id,merchant,beneficiary,amount,disposition,proposed_by,reason,created,state,reviewed_by,review_reason,reviewed FROM saved_claims;
              DROP TABLE saved_claims;
              CREATE UNIQUE INDEX merchant_claim_active ON merchant_claims(order_id) WHERE state IN ('pending','approved');
              DROP TABLE c2c_evidence; DROP TABLE c2c_review_rooms; DROP TABLE c2c_reviews; DROP TABLE c2c_review_migration;
            """)
            db.execute('UPDATE users SET frozen=1 WHERE id=?',(mid,))
        self.f.start()
        self.assertEqual(self.money(m,b),before)
        a=self.cases(b,oid)[0];p=self.cases(b,pending)[0]
        self.assertEqual((a['originState'],a['claim']['id'],a['restricted']),('unknown',proposal,True))
        self.assertEqual((p['originState'],p['restricted']),('pending',True))
        self.assertEqual(self.detail(b,a['seq'])['ticket'],ticket)
        self.assertTrue(self.detail(self.support,a['seq'])['assigned'])
        self.f.stop();self.f.start()
        self.assertEqual(len(self.cases(b,oid)),1)
        self.f.cmd(self.admin,'bond_review',id=proposal,decision='approved',reason='升级后继续处理')
        self.assertEqual(self.wallet(b),1012)
        self.assertEqual(self.wallet(m,'merchant_bond',field='held'),98)
        with closing(sqlite3.connect(self.f.db)) as db:self.assertEqual(db.execute('PRAGMA foreign_key_check').fetchall(),[])


class Reconciliation(ReviewHelpers):
    def report(self):
        return self.f.api('/c2c/reconciliation',self.admin)

    def cli(self, db_path=None):
        return subprocess.run([BIN,'audit-c2c'], env={**self.f.env,'EXCHANGE_DB':str(db_path or self.f.db)},
                              capture_output=True,text=True,timeout=10)

    def test_both_ad_directions_reserved_collateral_and_device_access(self):
        initial = self.report()['summary']
        m,mid,b,bid,ad = self.users()
        sell = self.new(b,ad)
        buying = self.f.cmd(m,'ad',side='buy',price='7',minimum='1',maximum='20',quantity='30',methods=['bank'])['id']
        self.new(b,buying,'4')
        self.f.api('/c2c/reconciliation',want=401)
        self.f.api('/c2c/reconciliation',self.admin,device=uuid.uuid4().hex,want=401)
        for token in [m,b,self.support]:
            self.f.api('/c2c/reconciliation',token,want=403)
        snapshot = self.report()['summary']
        self.assertEqual(snapshot['mismatches'],0)
        for key,delta in [('adStock',70),('orderEscrow',14),('expectedHold',84),('fundingHeld',84),('bond',100)]:
            self.assertEqual(Decimal(snapshot[key])-Decimal(initial[key]),delta,key)
        self.f.cmd(b,'p2p_step',id=sell,step='cancel')
        case = self.f.cmd(b,'c2c_after_sale',id=sell,issue='paid_after_cancel',reason='测试流水')['review']
        self.chat(self.support,case)
        proposal = self.f.cmd(self.support,'bond_propose',order=sell,review=case,disposition='bond_only',
                              quantity='7',reason='核对付款记录')['id']
        reserved = self.report()['summary']
        self.assertEqual(Decimal(reserved['reserved'])-Decimal(initial['reserved']),7)
        self.assertEqual(reserved['mismatches'],0)
        self.f.cmd(self.admin,'bond_review',id=proposal,decision='approved',reason='独立核对')
        settled = self.report()['summary']
        self.assertEqual(settled['reserved'],initial['reserved'])
        self.assertEqual(settled['belowRequired'],initial['belowRequired']+1)
        self.assertEqual(settled['mismatches'],0)
        self.assertEqual(Decimal(settled['bondJournal'])-Decimal(initial['bondJournal']),93)
        completed = self.cli()
        self.assertEqual(completed.returncode,0,completed.stderr)
        self.assertEqual(json.loads(completed.stdout)['summary']['bond'],settled['bond'])
        missing = self.f.path/'audit-missing.sqlite3'
        self.assertNotEqual(self.cli(missing).returncode,0)
        self.assertFalse(missing.exists())

    def test_offsetting_owner_differences_and_bond_journal_are_reported(self):
        m,mid,b,bid,ad = self.users()
        self.new(b,ad)
        with closing(sqlite3.connect(self.f.db)) as db:
            def alter(n):
                with db:
                    for uid,delta,wallet in [(mid,-n,'funding'),(bid,n,'funding'),(mid,-n,'merchant_bond')]:
                        db.execute("UPDATE wallets SET held=held+? WHERE uid=? AND wallet=? AND asset='USDT'",(delta,uid,wallet))
            alter(1)
            try:
                report = self.report()
                self.assertEqual(report['summary']['mismatches'],2)
                self.assertEqual(report['summary']['expectedHold'],report['summary']['fundingHeld'])
                checks = {row['user']:set(row['checks']) for row in report['items']}
                self.assertEqual(checks,{mid:{'funding_hold','bond_journal'},bid:{'funding_hold'}})
                cli = self.cli()
                self.assertNotEqual(cli.returncode,0)
                lines = [json.loads(line) for line in cli.stdout.splitlines()]
                self.assertEqual({r['account']['user'] for r in lines if r['type']=='difference'},{mid,bid})
                self.assertEqual(lines[-1]['summary']['mismatches'],2)
            finally:
                alter(-1)
        self.assertEqual(self.report()['items'],[])

    def test_platform_totals_above_i64_and_cli_streams_every_difference(self):
        m,mid,b,bid,ad = self.users()
        other,oid,_,_,ad2 = self.users()
        baseline = self.report()['summary']
        amount = 5_000_000_000_000_000_000
        with closing(sqlite3.connect(self.f.db)) as db:
            def set_stock(value):
                with db:
                    for uid,offer in [(mid,ad),(oid,ad2)]:
                        db.execute("UPDATE ads SET remaining=? WHERE id=?",(value,offer))
                        db.execute("UPDATE wallets SET held=? WHERE uid=? AND wallet='funding' AND asset='USDT'",(value,uid))
            set_stock(amount)
            try:
                large = self.report()['summary']
                self.assertEqual(large['mismatches'],0)
                self.assertEqual(Decimal(large['adStock'])-Decimal(baseline['adStock']),Decimal(2*amount)/10**8-160)
                self.assertEqual(large['fundingHeld'],large['expectedHold'])
            finally:
                set_stock(80*10**8)
            # Seed only synthetic accounts in this disposable ledger to exercise the web display cap.
            extra = ['audit-sample-'+uuid.uuid4().hex for _ in range(105)]
            with db:
                for uid in extra:
                    db.execute("INSERT INTO users(id,login,hash,nick,created) VALUES(?,?,?,'audit fixture',0)",(uid,uid,'unused'))
                    db.execute("INSERT INTO wallets(uid,wallet,asset,free,held) VALUES(?,'funding','USDT',0,1)",(uid,))
            try:
                page = self.report()
                self.assertEqual((len(page['items']),page['sampleLimit'],page['summary']['mismatches']),(100,100,105))
                cli = self.cli()
                self.assertNotEqual(cli.returncode,0)
                accounts = {r['account']['user'] for r in map(json.loads,cli.stdout.splitlines()) if r['type']=='difference'}
                self.assertEqual(accounts,set(extra))
            finally:
                with db:
                    db.executemany("DELETE FROM wallets WHERE uid=?",[(u,) for u in extra])
                    db.executemany("DELETE FROM users WHERE id=?",[(u,) for u in extra])
