import base64
import os
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path

import test_c2c
import test_withdrawals
from run_account_protection import advance_fixture_clock
from authenticator_fixture import enable, otp, setup
import withdrawal_book_fixture as book
from fast_guarantee_fixture import authorize, body_for, listing, open_appeal
from fixture import Instance
from test_c2c_fast import mature
from test_platform import PlatformCase
from test_c2c_incoming import second_service


class AuthenticatorFlows(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.token,self.owner,self.account=self.user('factor-owner')

    def enroll(self):
        settings=setup(self.f,self.token,self.account)
        self.assertTrue(enable(self.f,self.token,settings)['enabled'])
        return settings

    def test_setup_is_private_device_bound_and_old_sessions_follow_new_policy(self):
        f=self.f
        self.assertFalse(f.api('/auth/security',self.token)['authenticator']['enabled'])
        mail=f.email_proof('authenticator_enable',self.account,token=self.token)
        body={**self.account,**mail}
        values=f.api('/auth/authenticator/setup',self.token,body)
        self.assertEqual(values,f.api('/auth/authenticator/setup',self.token,body))
        self.assertTrue(base64.b64decode(values['qr']).startswith(b'\x89PNG'))
        self.assertEqual(len(base64.b32decode(values['setupKey'])),20)
        self.assertNotEqual(values['setupKey'],values['recoveryKey'])
        other,_,_=self.user('other-factor')
        f.api('/auth/authenticator/setup',other,body,want=422)
        f.api('/auth/authenticator/enable',other,{'enrollment':values['enrollment'],'authenticatorCode':otp(values['setupKey'])},want=422)
        self.assertTrue(enable(f,self.token,values)['enabled'])
        self.assertTrue(enable(f,self.token,values)['enabled'])
        self.assertTrue(self.me(self.token)['authenticatorEnabled'])
        summary=f.api('/auth/security',self.token)
        self.assertNotIn(values['setupKey'],str(summary));self.assertNotIn(values['recoveryKey'],str(summary))
        f.api('/auth/authenticator/setup',self.token,body,want=422)
        with closing(sqlite3.connect(f.db)) as db:
            stored=''.join(db.iterdump())
            for secret in (values['setupKey'],values['recoveryKey'],base64.b32decode(values['setupKey']).hex()):
                self.assertNotIn(secret,stored)
            self.assertEqual(db.execute('SELECT count(*) FROM authenticator_pending').fetchone()[0],0)
        admin=f.api('/login',data=f.staff['平台管理员'])['token']
        staff_row=next(item for item in f.api('/staff/users?q='+self.owner,admin) if item['id']==self.owner)
        self.assertTrue(staff_row['authenticator_enabled'])
        self.assertNotIn(values['setupKey'],str(staff_row))
        f.stop();f.start()
        self.assertEqual(f.api('/login',data=self.account)['step'],'verify_authenticator')
        result=f.api('/login',data={**self.account,'authenticatorCode':otp(values['setupKey'])})
        self.assertEqual(f.api('/auth/session',result['token'])['owner'],self.owner)
        f.api('/auth/session',self.token,want=401)
        f.cli('audit-device-activity')

    def test_new_device_and_lost_password_keep_email_and_authenticator_separate(self):
        f=self.f; key=self.enroll()['setupKey'];new=uuid.uuid4().hex*2
        step=f.api('/login',data=self.account,device=new)
        self.assertEqual(step,{'step':'verify_device','authenticatorRequired':True})
        proof=f.email_proof('device',self.account,device=new)
        login={**self.account,**proof}
        self.assertEqual(f.api('/login',data=login,device=new)['step'],'verify_authenticator')
        session=f.api('/login',data={**login,'authenticatorCode':otp(key)},device=new)['token']
        f.api('/auth/session',self.token,want=401)
        changed={**self.account,'password':uuid.uuid4().hex}
        recovery={**changed,**f.email_proof('recover',changed,device=new)}
        f.api('/auth/recover',data=recovery,device=new,want=428)
        f.api('/auth/recover',data={**recovery,'authenticatorCode':otp(key)},device=new,want=422)
        result=f.api('/auth/recover',data={**recovery,'authenticatorCode':otp(key,1)},device=new)
        f.api('/auth/session',session,device=new,want=401)
        self.assertTrue(f.api('/auth/security',result['token'],device=new)['authenticator']['enabled'])

    def test_signed_parallel_workers_consume_a_time_step_once_and_persist_failures(self):
        f=self.f;key=self.enroll()['setupKey']
        code=otp(key)
        wrong=next(f'{n:06}' for n in range(10) if f'{n:06}' not in {otp(key,i) for i in (-1,0,1)})
        with second_service(f) as peer:
            with ThreadPoolExecutor(2) as pool:
                def login(service):
                    from urllib.request import Request,urlopen
                    from urllib.error import HTTPError
                    import json
                    path='/login';body=json.dumps({**self.account,'authenticatorCode':code}).encode()
                    req=Request(service.base+'/api'+path,body,headers=f.request_headers(path,'POST',body))
                    try:
                        with urlopen(req,timeout=5) as response:return response.status
                    except HTTPError as e:return e.code
                statuses=list(pool.map(login,(f,peer)))
            self.assertEqual(sorted(statuses),[200,422])
            for service in (f,peer,f):
                service.api('/login',data={**self.account,'authenticatorCode':wrong},want=422)
            peer.api('/login',data={**self.account,'authenticatorCode':wrong},want=429)
        f.stop();f.start()
        f.api('/login',data={**self.account,'authenticatorCode':otp(key,1)},want=429)

    def test_lost_authenticator_offline_recovery_revokes_sessions_and_holds_funds(self):
        f=self.f;setting=self.enroll()
        challenge=f.email_proof('authenticator_reset',self.account)
        body={**self.account,**challenge}
        f.api('/auth/authenticator/reset',data={**body,'recoveryKey':setting['setupKey']},want=422)
        success=f.api('/auth/authenticator/reset',data={**body,'recoveryKey':setting['recoveryKey']})
        self.assertFalse(success['enabled'])
        self.assertGreaterEqual(success['outboundUntil'],int(time.time())+48*3600-2)
        read={**challenge,'email':self.account['email'],'purpose':'authenticator_reset'}
        self.assertEqual(f.api('/auth/authenticator/receipt',data=read),success)
        f.api('/auth/authenticator/receipt',data=read,device=uuid.uuid4().hex*2,want=422)
        f.api('/auth/session',self.token,want=401)
        f.api('/auth/authenticator/reset',data={**body,'recoveryKey':setting['recoveryKey']},want=422)
        self.assertEqual(f.api('/login',data=self.account)['step'],'verify_device')
        fresh=f.api('/login',data={**self.account,**f.email_proof('device',self.account)})['token']
        d=f.api('/auth/security',fresh)
        self.assertFalse(d['authenticator']['enabled'])
        self.assertEqual(d['restorationHoldUntil'],success['outboundUntil'])
        self.assertGreaterEqual(d['withdrawalCooldownUntil'],success['outboundUntil'])
        f.cmd(fresh,'p2p_order',ad='missing',quantity='1',want=422)
        f.cli('audit-wallets');f.cli('audit-device-activity')

    def test_remove_on_current_device_requires_both_codes_and_returns_private_receipt(self):
        f=self.f; s=self.enroll()
        proof=f.email_proof('authenticator_remove',self.account,token=self.token)
        body={**self.account,**proof}
        f.api('/auth/authenticator/remove',self.token,body,want=428)
        self.assertTrue(f.api('/auth/security',self.token)['authenticator']['enabled'])
        receipt=f.api('/auth/authenticator/remove',self.token,{**body,'authenticatorCode':otp(s['setupKey'])})
        f.api('/auth/session',self.token,want=401)
        self.assertEqual(f.api('/auth/authenticator/receipt',data={**proof,'purpose':'authenticator_remove','email':self.account['email']}),receipt)
        self.assertGreaterEqual(receipt['outboundUntil'],int(time.time())+172798)

    def test_password_change_and_account_restoration_preserve_the_existing_factor(self):
        f=self.f; s=self.enroll()
        proof=f.email_proof('password',self.account,token=self.token)
        body={**self.account,**proof,'newPassword':uuid.uuid4().hex}
        f.api('/auth/password',self.token,body,want=428)
        f.api('/auth/password',self.token,{**body,'authenticatorCode':otp(s['setupKey'])})
        changed={**self.account,'password':body['newPassword']}
        disable=f.email_proof('disable',changed)
        f.api('/auth/protection',data={**changed,**disable,'purpose':'disable'})
        advance_fixture_clock(f,self.owner)
        new={**changed,'password':uuid.uuid4().hex}
        restore={**new,**f.email_proof('restore',new),'purpose':'restore'}
        f.api('/auth/protection',data=restore,want=428)
        receipt=f.api('/auth/protection',data={**restore,'authenticatorCode':otp(s['setupKey'],1)})
        self.assertEqual(receipt['action'],'restore')
        self.assertEqual(f.api('/login',data=new)['step'],'verify_authenticator')

    def test_master_key_loss_fails_closed_without_minting_a_replacement(self):
        f=self.f;s=self.enroll();path=Path(str(f.db)+'.authenticator.key')
        self.assertEqual(os.stat(path).st_mode & 0o077,0)
        f.stop();saved=path.with_suffix('.temporary');path.rename(saved);f.start()
        f.api('/login',data={**self.account,'authenticatorCode':otp(s['setupKey'])},want=503)
        self.assertFalse(path.exists())
        f.stop();path.write_bytes(os.urandom(32));path.chmod(0o600);f.start()
        f.api('/login',data={**self.account,'authenticatorCode':otp(s['setupKey'])},want=503)
        f.stop();saved.replace(path);f.start()
        self.assertIn('token',f.api('/login',data={**self.account,'authenticatorCode':otp(s['setupKey'])}))

    def test_cash_movement_keeps_original_authorization_and_idempotent_receipt(self):
        case=test_withdrawals.Withdrawals()
        case.setUp()
        self.addCleanup(case.doCleanups)
        f=case.f
        pending=case.challenge()
        s=setup(f,case.user1,case.credentials)
        enable(f,case.user1,s)
        proof=case.proof(pending)
        original=case.wallet(case.user1)
        case.action(pending['item'],'confirm',proof,case.user1,428)
        self.assertEqual(case.wallet(case.user1),original)
        receipt=case.action(pending['item'],'confirm',{**proof,'authenticatorCode':otp(s['setupKey'])},case.user1)
        self.assertEqual(receipt['state'],'review')
        self.assertEqual(case.action(pending['item'],'confirm',{},case.user1),receipt)
        self.assertLess(case.wallet(case.user1),original)
        f.cli('audit-wallets');f.cli('audit-withdrawals')

    def test_fast_merchant_settlement_requires_the_bound_factor_before_holding_the_bond(self):
        f = self.f
        self.credit(self.token, 1000)
        admin = f.api('/login', data=f.staff['平台管理员'])['token']
        f.cmd(self.token, 'merchant_apply')
        f.cmd(admin, 'merchant_review', target=self.owner, decision='approved', required='100', reason='快捷交易核验')
        f.cmd(self.token, 'merchant_pledge', quantity='100')
        peer, _, _ = self.user('fast-counterparty')
        ad = listing(f, self.token, 'sell')
        order, review, photo = open_appeal(self, self.token, peer, ad, 'sell')
        mature(f, review)
        settings = self.enroll()
        command = body_for(f, self.token, order, photo)
        nonce = uuid.uuid4().hex
        proof = authorize(f, self.token, command, nonce)
        balance = self.wallet(self.token)
        f.api('/command', self.token, {**command, 'verification': proof}, nonce, want=428)
        self.assertEqual(self.wallet(self.token), balance)
        self.assertEqual(self.me(self.token)['bond']['fastHeld'], '0')
        self.assertEqual(f.api('/c2c/orders/' + order, peer)['state'], 'disputed')
        approval = {**proof, 'authenticatorCode': otp(settings['setupKey'])}
        receipt = f.api('/command', self.token, {**command, 'verification': approval}, nonce)
        self.assertEqual(receipt['fastGuarantee']['quantity'], '2')
        self.assertEqual(f.api('/command', self.token, command, nonce), receipt)
        self.assertEqual(self.me(self.token)['bond']['fastHeld'], '2')
        f.cli('audit-c2c')
        f.cli('audit-wallets')

    def test_address_book_and_whitelist_changes_use_the_current_factor_and_original_receipt(self):
        f = self.f
        dest = '0x' + 'd7'*20
        terms = {'revision':0,'action':'add','entry':book.entry(dest)}
        nonce = book.operation()
        before = book.proof(f,self.token,terms,nonce)
        key = self.enroll()['setupKey']
        def confirm(data, want=200):
            return f.api(book.BASE+'/confirm',self.token,{'terms':terms,**data},nonce,want=want)
        confirm({**before,'authenticatorCode':otp(key)},422)
        issued = f.api(book.BASE+'/challenge',self.token,terms,nonce)
        self.assertTrue(issued['authenticatorRequired'])
        self.assertNotEqual(issued['challenge'],before['challenge'])
        mail = book.proof(f,self.token,terms,nonce)
        confirm(mail,428)
        self.assertIsNone(f.api(book.BASE+'/receipt',self.token,terms,nonce)['item'])
        used = otp(key)
        receipt = confirm({**mail,'authenticatorCode':used})
        self.assertEqual(receipt['entry']['address'],dest)
        self.assertEqual(confirm(before),receipt)
        terms,nonce=book.settings(1,True,24),book.operation()
        mail=book.proof(f,self.token,terms,nonce)
        confirm(mail,428)
        confirm({**mail,'authenticatorCode':used},422)
        policy=confirm({**mail,'authenticatorCode':otp(key,1)})['policy']
        self.assertTrue(policy['enabled'])
        self.assertEqual(policy['lockHours'],24)
        f.cli('audit-withdrawals')

    def test_seller_release_with_funded_escrow_and_distinct_consumer(self):
        f=self.f
        self.credit(self.token,120)
        admin=f.api('/login',data=f.staff['平台管理员'])['token']
        f.cmd(self.token,'merchant_apply')
        f.cmd(admin,'merchant_review',target=self.owner,decision='approved',required='50',reason='测试核验')
        f.cmd(self.token,'merchant_pledge',quantity='50')
        ad=test_c2c.MerchantFlows.post(self,self.token,'60','40')['id']
        buyer,_,_=self.user('counterparty')
        order=f.cmd(buyer,'p2p_order',ad=ad,quantity='12')['id']
        f.cmd(buyer,'p2p_step',id=order,step='paid')
        setting=self.enroll();nonce=uuid.uuid4().hex
        proof=f.release_proof(self.token,order,nonce)
        base=dict(kind='p2p_step',step='release',id=order)
        f.api('/command',self.token,{**base,'verification':proof},nonce,want=428)
        self.assertEqual(self.wallet(buyer),0)
        confirmed=f.api('/command',self.token,{**base,'verification':{**proof,'authenticatorCode':otp(setting['setupKey'])}},nonce)
        self.assertEqual(f.api('/command',self.token,base,nonce),confirmed)
        self.assertEqual(self.wallet(buyer),12)
        f.cli('audit-c2c');f.cli('audit-wallets')
