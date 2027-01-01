import json
import os
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from pathlib import Path

import authenticator_fixture as totp
from mail_code_fixture import BASE, has_marker, letter, request_change, set_marker
from test_c2c_incoming import second_service
from test_platform import PlatformCase
import test_withdrawals as payouts


class MailCodes(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        payouts.Withdrawals.setUp(self)

    def test_device_terms_two_factors_idempotency_and_private_storage(self):
        f,t,c=self.f,self.user1,self.credentials
        other,_,peer_account=self.user('mail-code-other')
        peer_marker='Gc4_6T'
        set_marker(f,other,peer_marker)
        self.assertEqual(f.api('/auth/security',t)['mailCode'],{'enabled':False,'revision':0,'changedMs':None})
        for invalid in ['abc','abcdef12','Ab1.<5','Ab1测234','Ab1_23456','Ab1\n223']:
            f.api(BASE+'/challenge',t,{'revision':0,'newCode':invalid},uuid.uuid4().hex,want=422)
        factor=totp.setup(f,t,c)
        totp.enable(f,t,factor)
        marker='Ab7_Q2'
        op,form=request_change(f,t,0,marker)
        self.assertTrue(f.api(BASE+'/challenge',t,form['terms'],op)['authenticatorRequired'])
        f.api(BASE+'/confirm',other,form,op,want=422)
        f.api(BASE+'/confirm',t,form,op,want=428)
        f.api(BASE+'/confirm',t,{**form,'terms':{'revision':0,'newCode':'Xy8_H1'},'authenticatorCode':totp.otp(factor['setupKey'])},op,want=422)
        f.api(BASE+'/confirm',t,form,op,device='a'*64,want=401)
        form['authenticatorCode']=totp.otp(factor['setupKey'])
        with second_service(f) as peer, ThreadPoolExecutor(4) as pool:
            receipts=list(pool.map(lambda i:(peer if i%2 else f).api(BASE+'/confirm',t,form,op),range(8)))
        self.assertTrue(all(r==receipts[0] for r in receipts))
        self.assertEqual(f.api(BASE+'/receipt',t,{},op)['item'],receipts[0])
        self.assertIsNone(f.api(BASE+'/receipt',other,{},op)['item'])
        self.assertIsNone(f.api(BASE+'/receipt',self.admin,{},op)['item'])
        self.assertNotIn(marker,json.dumps(f.api('/auth/security',t)))
        f.api(BASE+'/challenge',t,{'revision':0,'newCode':'Qm9_Z1'},op,want=422)
        self.assertEqual(f.api('/auth/security',t)['events'][0]['action'],'mail_code_enable')
        with ThreadPoolExecutor(2) as pool:
            accounts=[c,peer_account]
            challenges=list(pool.map(lambda account:f.api('/auth/challenge',data={**account,'purpose':'recover'}),accounts))
        for account,challenge,expected in zip(accounts,challenges,[marker,peer_marker]):
            received=letter(f,challenge['challenge'])
            self.assertEqual(str(received['To']),account['email'])
            has_marker(received,expected)
        with closing(sqlite3.connect(f.db)) as db:
            self.assertEqual(db.execute('SELECT revision,length(iv),length(sealed) FROM account_mail_codes WHERE uid=?',(self.uid,)).fetchone(),(1,12,len(marker)+16))
            self.assertEqual(db.execute('SELECT count(*) FROM mail_code_changes WHERE uid=?',(self.uid,)).fetchone()[0],1)
            self.assertNotIn(marker,'\n'.join(db.iterdump()))
        f.cli('audit-device-activity')

    def test_marked_withdrawal_and_account_emails_fail_closed_without_key(self):
        f,t=self.f,self.user1
        marker='Pm9_4Xa'
        set_marker(f,t,marker)
        r=payouts.Withdrawals.challenge(self)
        m=letter(f,r['challenge'])
        has_marker(m,marker)
        self.assertEqual(str(m['To']),self.credentials['email'])
        for value in ('收款地址 '+r['item']['address'],'网络 ERC20','到账 12.345678 USDT','手续费 0.5 USDT','总扣款 12.845678 USDT'):
            self.assertIn(value,m.get_content())
        settled=f.api('/withdrawals/'+r['item']['id']+'/confirm',t,payouts.Withdrawals.proof(self,r))
        self.assertEqual(settled['state'],'review')
        self.assertEqual(self.wallet(t),Decimal('67.154322'))
        self.assertEqual(self.wallet(t,'withdrawal',field='held'),Decimal('12.845678'))
        f.cli('audit-withdrawals')
        f.cli('audit-wallets')
        other,_,other_account=self.user('unmarked')
        q=f.api('/auth/challenge',other,{**other_account,'purpose':'password'})
        has_marker(letter(f,q['challenge']),None)
        key=Path(f.env.get('EXCHANGE_AUTHENTICATOR_KEY_FILE',str(f.db)+'.authenticator.key'))
        private=key.read_bytes()
        f.stop()
        key.write_bytes(os.urandom(32))
        try:
            f.start()
            before=set((f.path/'mailbox').glob('*.eml'))
            f.api('/auth/challenge',data={**self.credentials,'purpose':'recover'},want=503)
            for p in set((f.path/'mailbox').glob('*.eml'))-before:
                self.assertNotIn('重置密码并更换登录设备',p.read_text())
        finally:
            f.stop()
            key.write_bytes(private)
            f.start()
        recovered=f.api('/auth/challenge',t,{**self.credentials,'purpose':'password'})
        has_marker(letter(f,recovered['challenge']),marker)

    term=payouts.Withdrawals.term

    def test_pending_statement_delivery_keeps_its_first_marker_across_rotation_and_restart(self):
        f,t=self.f,self.user1
        first='Db2_4G'
        latest='Xy9_Q12'
        set_marker(f,t,first)
        with closing(sqlite3.connect(f.db)) as db,db:
            db.execute("""CREATE TRIGGER mail_fixture_ack BEFORE UPDATE OF state ON statement_ready_mail
                WHEN NEW.state='sent' BEGIN SELECT RAISE(ABORT,'fixture lost mail acknowledgment'); END""")
        today=f.api('/statements',t)['today']
        terms=dict(kind='ledger',startDate=today,endDate=today,notifyEmail=True)
        item=f.api('/statements',t,terms,uuid.uuid4().hex)['item']
        def attempt():
            with closing(sqlite3.connect(f.db)) as db:
                row=db.execute('SELECT m.mail_id FROM statement_ready_mail m JOIN account_statements s USING(seq) JOIN mail_code_pending p USING(mail_id) WHERE s.id=?',(item['id'],)).fetchone()
            return row and (f.path/'mailbox'/(row[0]+'.eml')).is_file() and row[0]
        self.wait_for(attempt,12)
        mail_id=attempt()
        original=(f.path/'mailbox'/(mail_id+'.eml')).read_bytes()
        has_marker(letter(f,mail_id),first)
        set_marker(f,t,latest,1,first)
        f.stop()
        with closing(sqlite3.connect(f.db)) as db,db:
            db.execute('DROP TRIGGER mail_fixture_ack')
            db.execute('UPDATE statement_ready_mail SET ready_ms=0 WHERE mail_id=?',(mail_id,))
        f.start()
        def delivered():
            with closing(sqlite3.connect(f.db)) as db:
                return db.execute('SELECT state,attempts FROM statement_ready_mail WHERE mail_id=?',(mail_id,)).fetchone()==('sent',2)
        self.wait_for(delivered,12)
        self.assertEqual((f.path/'mailbox'/(mail_id+'.eml')).read_bytes(),original)
        with closing(sqlite3.connect(f.db)) as db:
            self.assertIsNone(db.execute('SELECT 1 FROM mail_code_pending WHERE mail_id=?',(mail_id,)).fetchone())
        q=f.api('/auth/challenge',t,{**self.credentials,'purpose':'password'})
        has_marker(letter(f,q['challenge']),latest)
        f.cli('audit-device-activity')
