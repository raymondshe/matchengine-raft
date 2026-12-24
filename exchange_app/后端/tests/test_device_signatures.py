"""Exercise device grants and authenticated flows using independently generated P-256 keys."""
import base64
import concurrent.futures
import re
import sqlite3
import unittest
import uuid
from contextlib import closing

from fixture import Instance
from test_c2c_incoming import second_service

from signed_device import SignedClient

class DeviceSignatures(unittest.TestCase):
    def setUp(self):
        self.f=Instance(legacy_lan=True).__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.phone=SignedClient(self.f)
        self.credentials={'email':uuid.uuid4().hex+'@signatures.test','password':uuid.uuid4().hex}

    def signup(self):
        return self.phone.api('/register',data={**self.credentials,**self.phone.email('register',self.credentials)})['token']

    def test_email_upgrade_single_device_and_restart(self):
        f,phone=self.f,self.phone
        old=f.signup(self.credentials)['token']
        uid=f.api('/auth/session',old)['owner']
        self.assertEqual(phone.api('/login',data=self.credentials)['step'],'verify_device')
        self.assertEqual(f.api('/auth/session',old)['owner'],uid)
        token=phone.api('/login',data={**self.credentials,**phone.email('device',self.credentials)})['token']
        self.assertTrue(phone.api('/auth/security',token)['deviceSignature'])
        f.api('/auth/session',old,want=401)
        f.api('/auth/session',token,want=401)
        other=SignedClient(f)
        other.api('/auth/session',token,want=401)
        spent=phone.envelope('/auth/session',token)
        self.assertEqual(phone.send(spent)['owner'],uid)
        pending=phone.envelope('/auth/session',token)
        f.stop();f.start()
        self.assertEqual(phone.send(spent,428)['code'],'DEVICE_CHALLENGE_EXPIRED')
        self.assertEqual(phone.send(pending)['owner'],uid)
        self.assertEqual(phone.send(pending,428)['code'],'DEVICE_CHALLENGE_EXPIRED')
        self.assertEqual(phone.api('/auth/session',token)['owner'],uid)

    def test_expired_challenge_and_independent_ledger(self):
        token=self.signup()
        packet=self.phone.envelope('/auth/session',token)
        with Instance() as independent:
            self.assertEqual(self.phone.send(packet,428,independent)['code'],'DEVICE_CHALLENGE_EXPIRED')
        with closing(sqlite3.connect(str(self.f.db)+'.device-proof.sqlite3')) as store:
            store.execute('UPDATE tickets SET expires_ms=0 WHERE nonce=?',(packet[2]['X-Device-Challenge'],))
            store.commit()
        self.assertEqual(self.phone.send(packet,428)['code'],'DEVICE_CHALLENGE_EXPIRED')
        self.phone.api('/auth/session',token)
        with closing(sqlite3.connect(str(self.f.db)+'.device-proof.sqlite3')) as store:
            self.assertEqual(store.execute('SELECT count(*) FROM tickets WHERE expires_ms=0').fetchone(),(0,))

    def test_signed_funding_transfer_replay_and_receipt(self):
        f,phone=self.f,self.phone;token=self.signup()
        uid=phone.api('/auth/session',token)['owner']
        raw=uid.replace('-','').ljust(40,'7')
        f.cli('add-address','ERC20','0x'+raw)
        phone.api('/command',token,{'kind':'address','network':'ERC20'},uuid.uuid4().hex)
        tx=f.transfer_event('ERC20',raw,'9.25')
        phone.api('/deposits/verify',token,{'network':'ERC20','asset':'USDT','txid':tx})
        transfer={'kind':'transfer','from':'funding','to':'spot','asset':'USDT','quantity':'3.25'}
        nonce=uuid.uuid4().hex
        envelope=phone.envelope('/command',token,transfer,nonce)
        with second_service(f) as peer, concurrent.futures.ThreadPoolExecutor(2) as pool:
            self.assertEqual(phone.send(phone.envelope('/auth/session',token),service=peer)['owner'],uid)
            replies=list(pool.map(lambda service:phone.send(envelope,want=None,service=service),(f,peer)))
        self.assertEqual(sorted(s for s,_ in replies),[200,428])
        receipt=next(v for code,v in replies if code==200)
        self.assertEqual(phone.api('/command',token,transfer,nonce)['id'],receipt['id'])
        wallets=phone.api('/me?positions=paged&c2c=paged',token)['wallets']
        balances={r['wallet']:r['free'] for r in wallets if r['asset']=='USDT'}
        self.assertEqual((balances['funding'],balances['spot']),('6','3.25'))
        f.cli('audit-wallets')
        self.assertEqual(f.api('/login',data=self.credentials)['step'],'verify_device')
        switched=f.api('/login',data={**self.credentials,**f.email_proof('device',self.credentials)})['token']
        self.assertFalse(f.api('/auth/security',switched)['deviceSignature'])
        phone.api('/auth/session',token,want=401)

    def test_native_multipart_authenticates_the_exact_picture_and_keeps_the_upload_limit(self):
        from test_c2c_payees import ROOT, change
        import zlib
        token=self.signup();phone=self.phone
        change_body=change('wechat',fields={'qr':'wxp://SignedPhotoTest'})
        nonce=uuid.uuid4().hex
        code=phone.api(ROOT+'/challenge',token,change_body,nonce)['challenge']
        letter=(self.f.path/'mailbox'/(code+'.eml')).read_text()
        verification={'challenge':code,'code':re.search(r'验证码 (\d{8})',letter).group(1)}
        saved=phone.api('/command',token,{**change_body,'verification':verification},nonce)
        qr=phone.api(ROOT+'/'+saved['id']+'/qr',token)
        picture=base64.b64decode(qr['base64'],validate=True)
        # A valid PNG with a large ancillary comment exercises the mobile upload limit.
        message=b'Comment\0'+b'A'*(2*1024*1024)
        segment=b'tEXt'+message
        large=picture[:-12]+len(message).to_bytes(4,'big')+segment+zlib.crc32(segment).to_bytes(4,'big')+picture[-12:]
        def multipart(signed,body):
            route,method,headers,_=phone.envelope(ROOT+'/scan/wechat',token,raw=signed)
            boundary='device-'+uuid.uuid4().hex
            headers['Content-Type']='multipart/form-data; boundary='+boundary
            form=('--'+boundary+'\r\nContent-Disposition: form-data; name="receipt"; filename="test.png"\r\n'
                  'Content-Type: image/png\r\n\r\n').encode()+body+('\r\n--'+boundary+'--\r\n').encode()
            return route,method,headers,form
        for source in [picture,large]:
            response=phone.send(multipart(source,source))
            self.assertEqual(response['qr'],'wxp://SignedPhotoTest')
        phone.send(multipart(picture,large),401)

    def test_proof_covers_request_method_path_body_session_and_business_nonce(self):
        token=self.signup();p=self.phone
        pth='/command';transfer={'kind':'transfer','from':'funding','to':'spot','asset':'USDT','quantity':'1'}
        for field in ['method','path','data','Authorization','Idempotency-Key','X-Protection-Access']:
            path,method,headers,body=p.envelope('/auth/protection/help/messages' if field=='method' else pth,token,transfer,uuid.uuid4().hex)
            if field=='method':method='GET'
            elif field=='path':path+='?changed=1'
            elif field=='data':body+=b' '
            else:headers[field]='different'
            self.assertIn('签名',p.send((path,method,headers,body),401)['error'])
        p.api('/auth/security',token)
