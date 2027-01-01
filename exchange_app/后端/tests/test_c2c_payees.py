"""Saved receiving instructions through real HTTP, email, escrow and reconciliation."""
import base64
import json
import re
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from test_c2c_ads import AdHelpers

ROOT = '/c2c/payment-methods'
def change(channel, *, fields=None, action='add', current=None):
    body = dict(kind='c2c_payee', channel=channel, action=action,
                id=current['id'] if current else str(uuid.uuid4()), revision=current['revision'] if current else 0)
    if fields is not None:
        body['fields'] = fields
    return body

def ref(method):
    return {k:method[k] for k in ('id','revision')}

def email_code(f, token, body, nonce):
    challenge = f.api(ROOT+'/challenge',token,body,nonce)
    letter = (f.path/'mailbox'/(challenge['challenge']+'.eml')).read_text()
    assert body['id'] in letter
    for full in (body.get('fields',{}).get('account'), body.get('fields',{}).get('qr')):
        if full and len(full)>4: assert full not in letter
    return dict(challenge=challenge['challenge'],code=re.search(r'验证码 (\d{8})',letter).group(1))

def save(f, token, body):
    nonce=uuid.uuid4().hex
    proof=email_code(f,token,body,nonce)
    return f.api('/command',token,{**body,'verification':proof},nonce)

class PaymentMethods(AdHelpers):
    def submit(self,token,body):
        return save(self.f,token,body)

    def audit_counts(self,methods,orders):
        summary=self.audit()['summary']
        self.assertEqual((summary['activePaymentMethods'],summary['routedOrders'],summary['paymentMethodDifferences'],summary['mismatches']),(methods,orders,0,0))

    def test_ad_and_both_order_parties_keep_the_exact_verified_version(self):
        m,mid=self.merchant('payee-merchant')
        b,_,_=self.user('payee-buyer')
        other,_,_=self.user('payee-other')
        original='https://qr.alipay.com/SampleTestA'
        old=self.submit(m,change('alipay',fields=dict(label='private merchant label',account='shop-1111',qr=original)))
        merchant_ad=self.f.cmd(m,'ad',price='7',side='sell',minimum='1',maximum='20',quantity='50',
            methods=['alipay','bank'],payAccounts={'bank':'manual bank instruction'},payMethods={'alipay':ref(old)})['id']
        self.assertNotIn(old['id'],str(self.market(channel='alipay')))
        self.assertNotIn('shop-1111',str(self.terms(self.admin,merchant_ad)))
        selected=self.terms(m,merchant_ad)['payMethods']['alipay']
        self.assertEqual(ref(selected),ref(old))
        ord1=self.f.cmd(b,'p2p_order',ad=merchant_ad,quantity='2',channel='alipay')['id']
        new=self.submit(m,change('alipay',fields=dict(label='updated',account='shop-2222',qr='https://qr.alipay.com/SampleTestB'),action='edit',current=old))
        ord2=self.place(other,self.preview(other,qty='3',rail='alipay'))['id']
        for participant in (m,b):
            details=self.read(participant,ord1)
            self.assertEqual((details['receivingMethod']['account'],details['receivingMethod']['revision']),('shop-1111',1))
            self.assertNotIn(original,str(details))
            self.assertNotIn('private merchant label',str(details))
        self.assertEqual(self.read(m,ord2)['receivingMethod']['account'],'shop-2222')
        self.assertNotIn('account',self.read(self.admin,ord1)['receivingMethod'])
        route='/c2c/orders/'+ord1+'/payment-qr'
        first=self.f.api(route,b)
        self.assertNotEqual(first['base64'],self.f.api('/c2c/orders/'+ord2+'/payment-qr',m)['base64'])
        self.assertEqual(first['base64'],self.f.api(route,m)['base64'])
        for t in (other,self.admin,self.support):self.f.api(route,t,want=404)
        self.f.api(ROOT+'/'+old['id'],b,want=404)
        archived=change('alipay',action='remove',current=new)
        self.f.api(ROOT+'/challenge',m,archived,uuid.uuid4().hex,want=422)
        self.manage(m,self.terms(m,merchant_ad),'pause')
        self.submit(m,archived)
        self.manage(m,self.terms(m,merchant_ad),'resume',want=(404,422,409))
        self.assertEqual(self.f.api(route,b)['base64'],first['base64'])
        self.assertEqual(self.f.api(ROOT,m)['items'],[])
        self.f.cmd(b,'p2p_step',id=ord1,step='paid',payerReference='simulated-offline-payment')
        self.f.release(m,ord1)
        self.assertEqual(self.wallet(b),2)
        self.assertEqual(self.read(b,ord1)['receivingMethod'],dict(channel='alipay',revision=1,hasQr=False,masked='••••1111'))
        self.f.api(route,b,want=404)
        self.f.cmd(other,'p2p_step',id=ord2,step='cancel')
        self.audit_counts(0,2)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            for statement in (
                'UPDATE c2c_payee_versions SET qr=qr WHERE method=?',
                'DELETE FROM c2c_payee_versions WHERE method=?',
                'UPDATE c2c_order_payees SET revision=revision WHERE method=?',
                'DELETE FROM c2c_order_payees WHERE method=?'
            ):
                with self.assertRaisesRegex(sqlite3.IntegrityError,'append-only|original receiving method'):
                    db.execute(statement,(old['id'],))
            db.execute('UPDATE p2p_orders SET payinfo=? WHERE id=?',('different instructions',ord1))
        report=self.audit()
        self.assertEqual(report['summary']['paymentMethodDifferences'],1)
        self.assertIn(ord1,str(report['items']))
        self.assertNotIn('shop-1111',str(report))

    def test_taker_sale_bank_and_wechat_express_select_only_own_active_account(self):
        m,_=self.merchant('payee-buy-ad')
        seller,_,_=self.user('payee-taker');self.credit(seller,40)
        other,_,_=self.user('payee-other')
        bank=self.submit(seller,change('bank',fields=dict(bank='测试银行',account='1234 5678-9012')))
        wechat=self.submit(seller,change('wechat',fields=dict(qr='wxp://Fixture-Wechat')))
        ads=self.ad(m,'7.20',side='buy',rails=('bank','wechat'))
        order=lambda token,rail,method,want=200,**kw:self.f.cmd(token,'p2p_order',ad=ads,quantity='4',channel=rail,payee=ref(method),want=want,**kw)
        order(other,'bank',bank,404)
        order(seller,'wechat',bank,422)
        order(seller,'bank',bank,422,payment='also manual')
        oid=order(seller,'bank',bank)['id']
        self.assertEqual(self.read(m,oid)['receivingMethod']['account'],'123456789012')
        self.assertEqual(self.read(seller,oid)['receivingMethod']['bank'],'测试银行')
        q=self.preview(seller,'5','USDT','sell','wechat')
        xid=self.place(seller,q,payee=ref(wechat))['id']
        result=self.read(m,xid)
        self.assertEqual((result['express']['id'],result['receivingMethod']['hasQr'],result['receivingMethod']['masked']),(q['id'],True,'收款码'))
        self.f.cmd(m,'p2p_step',id=xid,step='paid')
        self.f.release(seller,xid)
        self.f.cmd(m,'p2p_step',id=oid,step='cancel')
        self.assertEqual((self.wallet(seller),self.wallet(seller,field='held')),(35,0))
        self.audit_counts(2,2)

    def test_verification_retry_receipt_scope_stale_revision_device_and_abandon(self):
        t,uid,creds=self.user('payee-auth');other,_,_=self.user('payee-scope')
        b=change('bank',fields=dict(account='402000123456',bank='测试行'))
        n=uuid.uuid4().hex
        proof=email_code(self.f,t,b,n)
        proof2=email_code(self.f,t,b,n)
        self.assertEqual(proof,proof2)
        self.f.api('/command',t,{**b,'fields':dict(account='402000123457',bank='测试行'),'verification':proof},n,want=422)
        self.f.api('/command',t,{**b,'verification':proof},uuid.uuid4().hex,want=422)
        body={**b,'verification':proof}
        with ThreadPoolExecutor(6) as ex:
            results=list(ex.map(lambda _:self.f.api('/command',t,body,n),range(6)))
        self.assertTrue(all(r==results[0] for r in results))
        terms={k:b[k] for k in ('id','revision','action')}
        self.assertEqual(self.f.api(ROOT+'/receipt',t,terms,n)['item'],results[0])
        self.assertIsNone(self.f.api(ROOT+'/receipt',other,terms,n)['item'])
        self.assertNotIn(b['fields']['account'],str(self.f.api(ROOT,t)))
        edit=change('bank',action='edit',current=results[0],fields=dict(bank='测试行',account='402000123458'))
        a,late=(uuid.uuid4().hex for _ in range(2))
        verified=email_code(self.f,t,edit,a);old_proof=email_code(self.f,t,edit,late)
        self.f.api('/command',t,{**edit,'verification':verified},a)
        self.f.api('/command',t,{**edit,'verification':old_proof},late,want=409)
        next_body=change('alipay',fields=dict(account='temporary-1234'))
        key=uuid.uuid4().hex;waiting=email_code(self.f,t,next_body,key)
        other_terms={k:next_body[k] for k in terms}
        cancelled=self.f.api(ROOT+'/receipt',t,{**other_terms,'abandon':True},key)['item']
        self.assertTrue(cancelled['abandoned'])
        self.f.api('/command',t,{**next_body,'verification':waiting},key,want=(409,422))
        key=uuid.uuid4().hex;proof=email_code(self.f,t,next_body,key)
        new_device=uuid.uuid4().hex+uuid.uuid4().hex
        fresh=self.f.api('/login',data={**creds,**self.f.email_proof('device',creds,device=new_device)},device=new_device)['token']
        self.f.api(ROOT,t,want=401)
        self.f.api('/command',fresh,{**next_body,'verification':proof},key,device=new_device,want=422)
        self.audit_counts(1,0)

    def test_upload_actual_png_and_refuse_wrong_channel_and_exhausted_codes(self):
        t,uid,_=self.user('payee-code')
        b=change('wechat',fields=dict(qr='wxp://TestPaymentQr'))
        n=uuid.uuid4().hex;proof=email_code(self.f,t,b,n)
        wrong={**proof,'code':f"{(int(proof['code'])+1)%100000000:08d}"}
        for _ in range(5):self.f.api('/command',t,{**b,'verification':wrong},n,want=422)
        self.f.api('/command',t,{**b,'verification':proof},n,want=422)
        saved=self.submit(t,b)
        image=self.f.api(ROOT+'/'+saved['id']+'/qr',t)
        data=base64.b64decode(image['base64'],validate=True)
        self.assertTrue(data.startswith(b'\x89PNG'))
        def scan(rail,token,picture):
            path=ROOT+'/scan/'+rail
            headers=self.f.request_headers(path,'POST',picture,token)
            req=Request(self.f.base+'/api'+path,data=picture,headers={**headers,'Content-Type':'image/png'})
            try:r=urlopen(req,timeout=8)
            except HTTPError as e:r=e
            with r:return r.status,json.load(r)
        status,reply=scan('wechat',t,data)
        self.assertEqual((status,reply['owner'],reply['qr'],reply['base64']),(200,uid,b['fields']['qr'],image['base64']))
        self.assertEqual(scan('alipay',t,data)[0],422)
        self.assertEqual(scan('bank',t,data)[0],422)
        self.assertEqual(scan('wechat','',data)[0],401)
        self.assertEqual(scan('wechat',t,b'')[0],422)
        self.f.api(ROOT,self.support,want=422)
        self.audit_counts(1,0)

    def test_active_limit_freeze_and_two_competing_edits(self):
        t,uid,_=self.user('payee-limits')
        first=None
        for i in range(20):
            body=change('bank',fields=dict(bank='测试行',account=str(620000000000+i)))
            if i==10:
                self.f.api(ROOT+'/challenge',t,body,uuid.uuid4().hex,want=429)
                with closing(sqlite3.connect(self.f.db)) as db,db:
                    db.execute("UPDATE email_challenges SET created=created-3601 WHERE purpose='c2c_payee'")
            item=self.submit(t,body)
            if first is None:first=item
        self.assertEqual(len(self.f.api(ROOT,t)['items']),20)
        self.f.api(ROOT+'/challenge',t,change('wechat',fields=dict(account='new-test')),uuid.uuid4().hex,want=422)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("UPDATE email_challenges SET created=created-3601 WHERE purpose='c2c_payee'")
        updates=[]
        for i in range(2):
            body=change('bank',action='edit',current=first,fields=dict(bank='测试行',account=str(620000001234+i)))
            key=uuid.uuid4().hex
            updates.append(({**body,'verification':email_code(self.f,t,body,key)},key))
        with ThreadPoolExecutor(2) as ex:
            results=list(ex.map(lambda args:self.f.api('/command',t,*args,want=(200,409)),updates))
        self.assertEqual(sum(r.get('revision')==2 for r in results),1)
        current=self.f.api(ROOT+'/'+first['id'],t)['item']
        remove=change('bank',action='remove',current=current)
        n=uuid.uuid4().hex;proof=email_code(self.f,t,remove,n)
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=True,reason='test payment method protection')
        self.f.api('/command',t,{**remove,'verification':proof},n,want=(401,403,422))
        self.audit_counts(20,0)

    def test_staff_case_visibility_and_payment_deadline(self):
        m,_=self.merchant('payee-case')
        b,_,_=self.user('payee-customer')
        stored=self.submit(m,change('wechat',fields={'account':'test-contact-9876','qr':'wxp://Test-Customer'}))
        ad=self.f.cmd(m,'ad',side='sell',price='7',quantity='20',minimum='1',maximum='5',
                      methods=['wechat'],payMethods={'wechat':ref(stored)})['id']
        create=lambda:self.f.cmd(b,'p2p_order',ad=ad,channel='wechat',quantity='1')['id']
        first=create()
        self.read(self.support,first,404)
        appeal=self.f.cmd(b,'p2p_step',id=first,step='dispute',reason='收款回执核对')
        self.f.cmd(self.support,'claim_ticket',id=appeal['ticket'])
        for staff in (self.support,self.admin):
            detail=self.read(staff,first)
            self.assertEqual(detail['receivingMethod'],dict(channel='wechat',revision=1,hasQr=False,masked='••••9876'))
            self.assertNotIn('test-contact-',json.dumps(detail))
            self.f.api('/c2c/orders/'+first+'/payment-qr',staff,want=404)
        second=create()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE p2p_orders SET deadline=unixepoch()-1 WHERE id=?',(second,))
        self.f.api('/c2c/orders/'+second+'/payment-qr',b,want=404)
        receipt=self.read(b,second)
        self.assertEqual(receipt['payinfo'],'')
        self.assertNotIn('account',receipt['receivingMethod'])
        self.assertFalse(receipt['receivingMethod']['hasQr'])
        listed=next(o for o in self.f.api('/c2c/orders',b)['items'] if o['id']==second)
        self.assertFalse(listed['has_payee_qr'])
        self.assertEqual(listed['payinfo'],'')
