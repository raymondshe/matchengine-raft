"""Auth transitions against disposable mailboxes and the public device-bound API."""
import os
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing

from test_platform import PlatformCase


def new_device():
    return os.urandom(32).hex()


class EmailSecurity(PlatformCase):
    def test_signed_in_password_change_revokes_sessions_reserves_orders_and_starts_protection(self):
        old,uid,creds=self.user('trusted-password')
        self.credit(old,30);self.move(old,'spot',20)
        oid=self.order(old,'buy','.004','2000')['id']
        original=self.f.api('/auth/security',old)
        second=new_device()
        previous_device_code=self.f.email_proof('device',creds,second)
        proof=self.f.email_proof('password',creds,token=old)
        self.assertIn('在当前登录设备更换密码',(self.f.path/'mailbox'/(proof['challenge']+'.eml')).read_text())
        new=uuid.uuid4().hex
        update={**creds,**proof,'newPassword':new}
        self.f.api('/auth/password',old,{**update,'newPassword':creds['password']},want=422)
        self.f.api('/auth/password',old,{**update,'newPassword':'short'},want=422)
        self.f.api('/auth/password',old,{**update,'password':'wrong'},want=422)
        self.f.api('/auth/password',old,update,device=second,want=401)
        self.assertEqual(self.f.api('/auth/security',old)['withdrawalCooldownUntil'],0)
        def submit(_):
            return self.f.api('/auth/password',old,update,want=(200,401,422)).get('ok',False)
        with ThreadPoolExecutor(4) as pool:self.assertEqual(sum(pool.map(submit,range(4))),1)
        self.f.api('/me',old,want=401)
        self.f.api('/login',data=creds,want=401)
        self.f.stop();self.f.start()
        auth={**creds,'password':new}
        self.f.api('/login',data={**auth,**previous_device_code},device=second,want=422)
        self.assertEqual(self.f.api('/login',data=auth,device=second),{'step':'verify_device'})
        fresh=self.f.api('/login',data=auth)['token']
        report=self.f.api('/auth/security',fresh)
        self.assertEqual((report['owner'],report['boundMs']),(uid,original['boundMs']))
        self.assertEqual([e['action'] for e in report['events'][:2]],['login','password'])
        self.assertEqual(report['withdrawalCooldownUntil'],report['events'][1]['at_ms']//1000+86400)
        self.assertEqual(report['withdrawalCooldownUntil'],self.f.api('/withdrawals',fresh)['cooldownUntil'])
        self.assertEqual(self.wallet(fresh,'spot',field='held'),8)
        self.f.cmd(fresh,'cancel_order',id=oid)
        self.assertEqual(self.wallet(fresh,'spot'),20)

    def test_password_challenge_is_bound_to_role_owner_device_and_exact_session(self):
        old,uid,creds=self.user('protected-password')
        other,other_id,foreign=self.user('different-password')
        body={**creds,'purpose':'password'}
        self.f.api('/auth/challenge',data=body,want=401)
        self.f.api('/auth/challenge',other,body,want=422)
        self.f.api('/auth/challenge',old,{**body,'password':'wrong'},want=422)
        self.f.api('/auth/challenge',old,body,device=new_device(),want=401)
        proof=self.f.email_proof('password',creds,token=old)
        new=uuid.uuid4().hex
        self.f.api('/auth/recover',data={**creds,**proof,'password':new},want=422)
        self.f.api('/auth/password',other,{**foreign,**proof,'newPassword':new},want=422)
        self.f.api('/auth/password',self.admin,{**creds,**proof,'newPassword':new},want=422)
        # Re-login on the same install keeps the device generation but changes the current session.
        fresh=self.f.api('/login',data=creds)['token']
        self.f.api('/auth/password',old,{**creds,**proof,'newPassword':new},want=401)
        self.f.api('/auth/password',fresh,{**creds,**proof,'newPassword':new},want=422)
        self.assertEqual(self.f.api('/auth/security',fresh)['withdrawalCooldownUntil'],0)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            self.assertEqual(db.execute('SELECT attempts FROM email_challenges WHERE id=?',(proof['challenge'],)).fetchone(),(0,))
            db.execute('UPDATE email_challenges SET created=created-46 WHERE id=?',(proof['challenge'],))
        proper=self.f.email_proof('password',creds,token=fresh)
        wrong=str((int(proper['code'])+1)%100000000).zfill(8)
        for value in [wrong]*5+[proper['code']]:
            self.f.api('/auth/password',fresh,{**creds,**proper,'code':value,'newPassword':new},want=422)
        self.assertEqual(self.f.api('/me',fresh)['user']['id'],uid)
        self.assertEqual(self.f.api('/me',other)['user']['id'],other_id)

    def test_security_history_is_device_scoped_and_reports_real_session_and_withdrawal_times(self):
        old,uid,creds=self.user('security-pages')
        other,_,_=self.user('security-private')
        initial=self.f.api('/auth/security',old)
        self.assertEqual(initial['withdrawalCooldownUntil'],0)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            expires=db.execute('SELECT expires FROM sessions WHERE uid=?',(uid,)).fetchone()[0]
            db.executemany("INSERT INTO device_audit(uid,action,label,at_ms) VALUES(?,'login',?,?)",[(uid,'历史设备 '+str(i),i) for i in range(24)])
        self.assertEqual(initial['sessionExpires'],expires)
        page=self.f.api('/auth/security',old)
        self.assertEqual([r['label'] for r in page['events']],['历史设备 '+str(i) for i in range(23,3,-1)])
        tail=self.f.api('/auth/security?before='+str(page['next']),old)
        self.assertIsNone(tail['next'])
        self.assertEqual([r['label'] for r in tail['events'][:-1]],['历史设备 '+str(i) for i in range(3,-1,-1)])
        self.f.api('/auth/security?before='+str(page['next']),other,want=422)
        device=new_device()
        fresh=self.f.api('/login',data={**creds,**self.f.email_proof('device',creds,device)},device=device)['token']
        self.f.api('/auth/security',old,want=401)
        current=self.f.api('/auth/security',fresh,device=device)
        self.assertEqual(current['withdrawalCooldownUntil'],self.f.api('/withdrawals',fresh,device=device)['cooldownUntil'])
        self.assertGreater(current['withdrawalCooldownUntil'],0)

    def test_forgetting_installation_revokes_trading_and_existing_device_challenges(self):
        old,uid,creds=self.user('forget-device')
        self.credit(old,20)
        self.move(old,'spot',10)
        placed=self.order(old,'buy','.004','2000')['id']
        other=new_device()
        stale=self.f.email_proof('device',creds,other)
        self.f.api('/auth/device/forget',old,{},device=other,want=401)
        self.assertTrue(self.f.api('/auth/device/forget',old,{})['ok'])
        self.f.stop();self.f.start()
        self.f.cmd(old,'cancel_order',id=placed,want=401)
        self.f.api('/auth/security',old,want=401)
        self.assertEqual(self.f.api('/login',data=creds),{'step':'verify_device'})
        self.f.api('/login',data={**creds,**stale},device=other,want=422)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            self.assertEqual(db.execute('SELECT COUNT(*) FROM sessions WHERE uid=?',(uid,)).fetchone()[0],0)
            db.execute('UPDATE email_challenges SET created=created-46 WHERE id=?',(stale['challenge'],))
        fresh=self.f.api('/login',data={**creds,**self.f.email_proof('device',creds)})['token']
        self.assertEqual([e['action'] for e in self.f.api('/auth/security',fresh)['events'][:2]],['device','forget'])
        self.assertEqual(self.wallet(fresh,'spot',field='held'),8)
        self.f.cmd(fresh,'cancel_order',id=placed)
        self.assertEqual(self.wallet(fresh,'spot'),10)

    def test_signup_verified_email_private_alias_and_token_binding(self):
        creds = {'email': ' Person.' + uuid.uuid4().hex[:8]+'@CUSTOMER.TEST ', 'password': uuid.uuid4().hex}
        self.f.api('/login', data={'login':'name_only','password':creds['password']}, want=422)
        self.f.api('/register', data=creds, want=422)
        proof = self.f.email_proof('register',creds)
        self.f.api('/register', data={**creds,**proof,'password':'short'},want=422)
        self.f.api('/register', data={**creds,**proof},device=new_device(),want=422)
        token = self.f.api('/register',data={**creds,**proof})['token']
        self.f.api('/register', data={**creds,**proof},want=422)
        self.assertTrue(self.me(token)['user']['nick'].startswith('用户'))
        self.assertEqual(self.f.api('/auth/security',token)['email'],creds['email'].strip().lower())
        self.f.api('/me',token,device='',want=401)
        self.f.api('/me',token,device=new_device(),want=401)
        with closing(sqlite3.connect(self.f.db)) as db:
            saved = db.execute('SELECT hash FROM users WHERE login=?',(creds['email'].strip().lower(),)).fetchone()[0]
            self.assertTrue(saved.startswith('$argon2id$'))
            self.assertFalse(db.execute('SELECT 1 FROM sessions WHERE token=?',(token,)).fetchone())
            self.assertFalse(db.execute('SELECT 1 FROM account_devices WHERE device_hash=?',(self.f.device,)).fetchone())
        self.assertEqual((self.f.path/'mailbox').stat().st_mode & 0o777,0o700)
        self.assertEqual((self.f.path/'mailbox'/(proof['challenge']+'.eml')).stat().st_mode & 0o777,0o600)

    def test_verified_switch_revokes_every_old_write_and_survives_restart(self):
        old,uid,creds=self.user('device-switch')
        self.credit(old,12)
        d=new_device()
        self.assertEqual(self.f.api('/login',data=creds,device=d),{'step':'verify_device'})
        proof=self.f.email_proof('device',creds,d)
        wrong=str((int(proof['code'])+1)%100000000).zfill(8)
        self.f.api('/login',data={**creds,**proof,'code':wrong},device=d,want=422)
        self.assertEqual(self.me(old)['user']['id'],uid)
        new=self.f.api('/login',data={**creds,**proof,'deviceLabel':'第二台设备'},device=d)['token']
        tx={'kind':'transfer','from':'funding','to':'spot','asset':'USDT','quantity':'1'}
        for t,k in [(old,self.f.device),(old,d),(new,self.f.device)]:
            self.f.api('/command',t,tx,uuid.uuid4().hex,device=k,want=401)
        self.f.api('/logout',old,data={},want=401)
        self.f.stop();self.f.start()
        self.f.api('/command',new,tx,uuid.uuid4().hex,device=d)
        p=self.f.api('/me',new,device=d)
        self.assertEqual(next(x['free'] for x in p['wallets'] if x['asset']=='USDT' and x['wallet']=='funding'),'11')
        self.assertEqual(self.f.api('/auth/security',new,device=d)['label'],'第二台设备')

    def test_two_simultaneous_email_authorizations_choose_one_device(self):
        old,uid,creds=self.user('atomic-device')
        keys=[new_device(),new_device()]
        proofs=[self.f.email_proof('device',creds,keys[0])]
        # Advance only this fixture's resend window without waiting 45 seconds.
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute('UPDATE email_challenges SET created=created-50 WHERE id=?',(proofs[0]['challenge'],))
        proofs.append(self.f.email_proof('device',creds,keys[1]))
        def switch(i):
            return self.f.api('/login',data={**creds,**proofs[i]},device=keys[i],want=(200,422))
        with ThreadPoolExecutor(2) as pool:
            result=list(pool.map(switch,range(2)))
        winners=[i for i,v in enumerate(result) if v.get('token')]
        self.assertEqual(len(winners),1)
        win=winners[0]
        self.assertEqual(self.f.api('/me',result[win]['token'],device=keys[win])['user']['id'],uid)
        self.f.api('/me',old,want=401)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT count(*) FROM sessions WHERE uid=?',(uid,)).fetchone()[0],1)

    def test_reset_invalidates_password_device_codes_and_previous_session(self):
        old,uid,creds=self.user('reset-device')
        d=new_device()
        stale=self.f.email_proof('device',creds,d)
        reset=self.f.email_proof('recover',creds,d)
        password=uuid.uuid4().hex
        fresh=self.f.api('/auth/recover',data={**creds,**reset,'password':password},device=d)['token']
        self.f.api('/auth/recover',data={**creds,**reset,'password':password},device=d,want=422)
        self.f.api('/login',data=creds,device=d,want=401)
        self.f.api('/me',old,want=401)
        self.f.api('/login',data={**creds,'password':password,**stale},want=422)
        self.assertEqual(self.f.api('/me',fresh,device=d)['user']['id'],uid)
        self.f.cmd(self.admin,'user_control',target=uid,field='banned',value=True,reason='隔离测试账户')
        self.f.api('/me',fresh,device=d,want=401)
        self.f.api('/login',data={**creds,'password':password},device=d,want=403)

    def test_legacy_binding_preserves_assets_and_rotates_optional_password(self):
        old,uid,creds=self.user('legacy-preserve')
        self.credit(old,27)
        login='legacy_'+uuid.uuid4().hex[:9]
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute('DELETE FROM account_devices WHERE uid=?',(uid,))
            db.execute('UPDATE users SET login=? WHERE id=?',(login,uid))
        self.f.api('/me',old,want=401)
        d=new_device()
        q={**creds,'login':login,'email':uuid.uuid4().hex+'@migration.test'}
        proof=self.f.email_proof('migrate',q,d)
        newpw=uuid.uuid4().hex
        token=self.f.api('/auth/migrate',data={**q,**proof,'newPassword':newpw},device=d)['token']
        self.f.api('/login',data={'email':q['email'],'password':creds['password']},device=d,want=401)
        me=self.f.api('/me',token,device=d)
        self.assertEqual(me['user']['id'],uid)
        self.assertEqual(next(r['free'] for r in me['wallets'] if r['wallet']=='funding' and r['asset']=='USDT'),'27')
        self.f.api('/auth/migrate',data={**q,**proof},device=d,want=401)

    def test_lockout_resend_and_expired_registration(self):
        creds={'email':uuid.uuid4().hex+'@customer.test','password':uuid.uuid4().hex}
        auth=self.f.api('/auth/challenge',data={**creds,'purpose':'register'})
        self.assertEqual(set(auth),{'challenge','expires','resendAfter','delivery'})
        self.f.api('/auth/challenge',data={**creds,'purpose':'register'},want=429)
        import re
        actual=re.search(r'验证码 (\d{8})',(self.f.path/'mailbox'/(auth['challenge']+'.eml')).read_text()).group(1)
        wrong=str((int(actual)+1)%100000000).zfill(8)
        for code in [wrong]*5 + [actual]:
            self.f.api('/register',data={**creds,'challenge':auth['challenge'],'code':code},want=422)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            x=db.execute('SELECT attempts,status,mac FROM email_challenges WHERE id=?',(auth['challenge'],)).fetchone()
            self.assertEqual(x[:2],(5,'used'))
            self.assertTrue(len(x[2])==32)
            db.execute('UPDATE email_challenges SET created=created-50 WHERE id=?',(auth['challenge'],))
        fresh=self.f.email_proof('register',creds)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute('UPDATE email_challenges SET expires=0 WHERE id=?',(fresh['challenge'],))
        self.f.api('/register',data={**creds,**fresh},want=422)
