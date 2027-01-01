"""Exercise account loss, device revocation and recovery through actual Rust HTTP entry points."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import secrets
import sqlite3
import uuid

from fixture import Instance
from test_platform import PlatformCase


class AccountProtection(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f=Instance().__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.admin=self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        self.support=self.f.api('/login',data=self.f.staff['客服坐席'])['token']
        self.new_device=secrets.token_hex(32)
        self.token,self.uid,self.creds=self.user('protected-customer')

    def proof(self,action,creds=None,device=None):
        data=creds or self.creds
        return {'purpose':action,'email':data['email'],**self.f.email_proof(action,data,device or self.new_device)}

    def submit(self,form,device=None,want=200):
        return self.f.api('/auth/protection',data=form,device=device or self.new_device,want=want)

    def sql(self,stmt,args=()):
        with closing(sqlite3.connect(self.f.db)) as db,db:
            return db.execute(stmt,args).fetchall()

    def elapsed(self):
        # Exercise the time boundary without changing the service's production clock or policy.
        from run_account_protection import advance_fixture_clock
        advance_fixture_clock(self.f,self.uid)

    def control(self,field,value):
        return self.f.cmd(self.admin,'user_control',target=self.uid,field=field,value=value,reason='独立的平台账户限制')

    def test_new_installation_stops_orders_protects_escrow_and_reconciles_receipts(self):
        buyer,_,_=self.user('counterparty')
        self.credit(self.token,1000)
        self.move(self.token,'spot',400)
        self.order(self.token,'buy','.1',1950)
        self.f.cmd(self.token,'merchant_apply')
        self.f.cmd(self.admin,'merchant_review',target=self.uid,decision='approved',required='50',reason='保证金账户')
        self.f.cmd(self.token,'merchant_pledge',quantity='50')
        ad=self.f.cmd(self.token,'ad',side='sell',price='7.1',quantity='100',minimum='5',maximum='30',method='转账',payment='测试收款')['id']
        buy=self.f.cmd(buyer,'p2p_order',ad=ad,quantity='10')['id']
        self.f.cmd(buyer,'p2p_step',id=buy,step='paid')
        form=self.proof('disable')
        with ThreadPoolExecutor(5) as pool:
            results=list(pool.map(lambda _:self.submit(form),range(5)))
        self.assertTrue(all(r==results[0] for r in results))
        r=results[0]
        self.assertEqual((r['action'],r['impact']['orders'],r['impact']['escrows'],r['impact']['ads']),('disable',1,1,1))
        self.assertEqual(r['restoreAfterMs']-r['disabledMs'],7200000)
        self.f.api('/me',self.token,want=401)
        self.f.cmd(self.token,'transfer',asset='USDT',quantity='1',want=401,**{'from':'funding','to':'spot'})
        self.f.api('/login',data=self.creds,want=403)
        self.assertEqual(self.f.api('/market?symbol=ETH')['book']['buy'],[])
        self.assertFalse(any(v['id']==ad for v in self.f.api('/ads')))
        self.assertEqual(self.sql('SELECT state FROM p2p_orders WHERE id=?',(buy,)),[('disputed',)])
        cash=dict((w,(free,held)) for w,free,held in self.sql("SELECT wallet,free,held FROM wallets WHERE uid=? AND asset='USDT'",(self.uid,)))
        self.assertEqual((cash['merchant_bond'][1],cash['funding'][1],cash['spot']), (50*10**8,10*10**8,(400*10**8,0)))
        desk='/staff/account-protection?owner='+self.uid
        self.f.api(desk,self.support,want=403)
        self.f.api(desk,buyer,want=403)
        self.f.stop();self.f.start()
        self.assertEqual(self.f.api('/auth/protection/receipt',data=form,device=self.new_device),r)
        self.assertEqual(self.f.api(desk,self.admin)['items'],[r])
        path='/auth/protection/funds?case='+r['id']+'&limit=1'
        item=self.f.api(path,self.admin)['items'][0]
        self.assertEqual((item['id'],item['before'],item['state'],item['amount']),(buy,'paid','disputed','10'))
        self.f.api(path,buyer,want=422)
        self.f.api(path,self.support,want=422)
        self.f.api('/staff/account-protection/audit',self.support,want=403)
        report=self.f.api('/staff/account-protection/audit',self.admin)
        self.assertEqual((report['cases'],report['funds'],report['mismatches']),(1,1,0),report)
        self.f.cli('audit-account-protection')
        self.f.cli('audit-c2c')

    def test_recovery_preserves_operator_ban_and_funds_freeze_and_enforces_outbound_window(self):
        self.credit(self.token,100)
        self.submit(self.proof('disable'))
        new_password=uuid.uuid4().hex
        restore={**self.proof('restore'),'password':new_password,'deviceLabel':'新设备'}
        self.submit(restore,want=422)
        self.elapsed()
        self.control('banned',True)
        self.submit(restore,want=422)
        self.control('banned',False)
        self.assertEqual(self.sql('SELECT banned FROM users WHERE id=?',(self.uid,)),[(1,)])
        # Administrative bans invalidate old security codes just like an account/device change.
        self.sql("UPDATE email_challenges SET created=created-46 WHERE uid=? AND purpose='restore'",(self.uid,))
        restore.update(self.proof('restore'))
        self.submit({**restore,'password':self.creds['password']},want=422)
        self.control('frozen',True)
        with ThreadPoolExecutor(3) as pool:
            receipts=list(pool.map(lambda _:self.submit(restore),range(3)))
        result=receipts[0]
        self.assertTrue(all(r==result for r in receipts))
        self.assertEqual(result['outboundAfterMs']-result['restoredMs'],172800000)
        self.f.api('/me',self.token,want=401)
        self.f.api('/login',data=self.creds,want=401)
        updated={**self.creds,'password':new_password}
        self.assertEqual(self.f.api('/login',data=updated),{'step':'verify_device'})
        fresh=self.f.api('/login',data=updated,device=self.new_device)['token']
        self.f.api('/me',fresh,want=401)
        info=self.f.api('/auth/security',fresh,device=self.new_device)
        self.assertEqual(info['lastProtection'],result)
        self.assertEqual(info['withdrawalCooldownUntil'],info['restorationHoldUntil'])
        self.assertTrue(self.f.api('/me',fresh,device=self.new_device)['user']['frozen'])
        self.control('frozen',False)
        def command(kind,body,want):
            return self.f.api('/command',fresh,{'kind':kind,**body},uuid.uuid4().hex,want,device=self.new_device)
        command('transfer',{'from':'funding','to':'spot','asset':'USDT','quantity':'1'},200)
        seller,sid,_=self.user('after-recovery-counterparty')
        self.credit(seller,100)
        self.f.cmd(seller,'merchant_apply')
        self.f.cmd(self.admin,'merchant_review',target=sid,decision='approved',required='10',reason='核对保护期限')
        self.f.cmd(seller,'merchant_pledge',quantity='10')
        ad=self.f.cmd(seller,'ad',side='sell',price='7',quantity='20',maximum='10',minimum='1',method='转账',payment='测试收款')['id']
        self.assertIn('48 小时',command('p2p_order',{'ad':ad,'quantity':'1'},422)['error'])
        self.assertEqual(self.f.api('/p2p/me',fresh,device=self.new_device)['restorationHoldUntil'],info['restorationHoldUntil'])
        from run_account_protection import expire_fixture_hold
        expire_fixture_hold(self.f,self.uid)
        self.assertEqual(self.f.api('/auth/security',fresh,device=self.new_device)['restorationHoldUntil'],0)
        buy=command('p2p_order',{'ad':ad,'quantity':'1'},200)['id']
        self.assertEqual(self.sql('SELECT state FROM p2p_orders WHERE id=?',(buy,)),[('pending',)])

    def test_wrong_scope_unauthorized_roles_and_guess_limit_leave_wallet_untouched(self):
        staff=self.f.staff['平台管理员']
        self.f.api('/auth/challenge',data={**staff,'purpose':'disable'},want=422)
        self.f.api('/auth/challenge',data={**self.creds,'purpose':'disable','password':'incorrect'},want=401)
        d=self.proof('disable')
        self.submit(d,device=self.f.device,want=422)
        self.submit({**d,'purpose':'restore','password':uuid.uuid4().hex},want=422)
        other,_,creds=self.user('other-owner')
        self.submit({**d,'email':creds['email']},want=422)
        for _ in range(5):
            self.submit({**d,'code':str((int(d['code'])+1)%100000000).zfill(8)},want=422)
        self.submit(d,want=422)
        self.f.api('/me',self.token)
        self.f.api('/me',other)
        self.assertEqual(self.sql('SELECT count(*) FROM account_protection_cases'),[(0,)])

    def help_api(self,key,device,body=None,query='',nonce=None,want=200):
        return self.f.api('/auth/protection/help/messages'+query,data=body,nonce=nonce,device=device,help_access=key,want=want)

    def test_disabled_owner_help_is_single_room_only_and_survives_lost_responses(self):
        self.submit(self.proof('disable'))
        self.control('banned',True)
        form={**self.proof('protection_help'),'body':'请协助核对我的账户保护。'}
        def enter():return self.f.api('/auth/protection/help',data=form,device=self.new_device)
        with ThreadPoolExecutor(4) as pool:grants=list(pool.map(lambda _:enter(),range(4)))
        self.assertTrue(all(g==grants[0] for g in grants))
        g=grants[0];key=g['access'];t=g['ticket']
        self.f.api('/me',key,device=self.new_device,want=401)
        self.f.api('/tickets/'+t+'/messages',key,device=self.new_device,want=401)
        self.f.api('/command',key,{'kind':'transfer','asset':'USDT','quantity':'1','from':'funding','to':'spot'},
                   uuid.uuid4().hex,401,self.new_device)
        ordinary,_,_=self.user('unrelated-room')
        normal=self.f.cmd(ordinary,'ticket',subject='其他业务',body='另一账户的私有消息')['id']
        alien=self.f.api('/tickets/'+normal+'/messages',ordinary)['messages'][0]['cursor']
        self.help_api(key,self.new_device,query='?after='+alien,want=422)
        self.help_api(key,self.new_device,{'action':'read','seq':alien},want=422)
        self.help_api(key,self.f.device,want=403)
        record=self.help_api(key,self.new_device)
        self.assertEqual([m['body'] for m in record['items']],[form['body']])
        staff=self.f.api('/tickets/'+t+'/messages',self.support)
        self.assertTrue(staff['needsClaim']);self.assertNotIn('protection',staff)
        self.f.cmd(self.support,'claim_ticket',id=t)
        self.assertTrue(self.f.api('/tickets/'+t+'/messages',self.support)['protection']['manualBan'])
        self.f.cmd(self.support,'message',id=t,body='已收到，请在本会话核对。')
        new=self.help_api(key,self.new_device,query='?after='+record['items'][0]['seq'])
        self.assertEqual((len(new['items']),new['items'][0]['mine']),(1,False))
        self.help_api(key,self.new_device,{'action':'read','seq':new['items'][0]['seq']})
        nonce=uuid.uuid4().hex
        def send():return self.help_api(key,self.new_device,{'action':'send','body':'确认收到'},nonce=nonce)
        with ThreadPoolExecutor(4) as pool:answers=list(pool.map(lambda _:send(),range(4)))
        self.assertTrue(all(x==answers[0] for x in answers))
        self.help_api(key,self.new_device,{'action':'send','body':'另一条内容'},nonce=nonce,want=422)
        self.assertEqual(self.sql("SELECT count(*) FROM messages WHERE ticket=? AND body='确认收到'",(t,)),[(1,)])
        self.f.stop();self.f.start()
        self.assertEqual(self.help_api(key,self.new_device)['items'][-1]['body'],'确认收到')
        self.assertEqual(self.f.api('/staff/account-protection/audit',self.admin)['mismatches'],0)
        self.help_api(key,self.new_device,{'action':'leave'})
        self.help_api(key,self.new_device,want=403)
        self.f.api('/auth/protection/help',data=form,device=self.new_device,want=422)

    def test_protection_chat_pages_and_expired_authorization(self):
        self.submit(self.proof('disable'))
        form={**self.proof('protection_help'),'body':'核对历次回复'}
        grant=self.f.api('/auth/protection/help',data=form,device=self.new_device)
        key,t=grant['access'],grant['ticket']
        self.f.cmd(self.support,'claim_ticket',id=t)
        for i in range(34):self.f.cmd(self.support,'message',id=t,body='核对消息 '+str(i))
        recent=self.help_api(key,self.new_device)
        self.assertEqual(len(recent['items']),30);self.assertTrue(recent['more'])
        first=self.help_api(key,self.new_device,query='?before='+recent['items'][0]['seq'])
        self.assertFalse(first['more'])
        sequence=[m['seq'] for m in first['items']+recent['items']]
        self.assertEqual(len(sequence),35);self.assertEqual(sequence,sorted(set(sequence),key=int))
        self.sql('UPDATE account_protection_help SET expires_ms=0 WHERE ticket=?',(t,))
        self.help_api(key,self.new_device,want=403)
        self.help_api(key,self.new_device,{'action':'send','body':'过期会话'},nonce=uuid.uuid4().hex,want=403)
        self.f.api('/auth/protection/help',data=form,device=self.new_device,want=422)
        self.f.cli('audit-support')

    def test_new_help_device_and_restore_revoke_old_help_without_creating_trade_sessions(self):
        self.submit(self.proof('disable'))
        one={**self.proof('protection_help'),'body':'第一次咨询'}
        first=self.f.api('/auth/protection/help',data=one,device=self.new_device)
        self.sql("UPDATE email_challenges SET created=created-46 WHERE uid=? AND purpose='protection_help'",(self.uid,))
        another=secrets.token_hex(32);two={**self.proof('protection_help',device=another),'body':'继续这次咨询'}
        second=self.f.api('/auth/protection/help',data=two,device=another)
        self.assertEqual(first['ticket'],second['ticket'])
        self.f.cmd(self.admin,'message',id=second['ticket'],body='已确认收到求助')
        self.help_api(first['access'],self.new_device,want=403);self.help_api(second['access'],another)
        self.assertEqual(self.sql('SELECT count(*) FROM sessions WHERE uid=?',(self.uid,)),[(0,)])
        self.elapsed()
        password=uuid.uuid4().hex
        self.submit({**self.proof('restore'),'password':password})
        self.help_api(second['access'],another,want=403)
        fresh=self.f.api('/login',data={**self.creds,'password':password},device=self.new_device)['token']
        normal=self.f.api('/tickets/'+second['ticket']+'/messages',fresh,device=self.new_device)
        self.assertTrue(normal['protection']['restoredMs'])
        self.assertEqual([m['body'] for m in normal['messages']],['第一次咨询','继续这次咨询','已确认收到求助'])
        self.assertNotIn('serviceQuality',normal)
        self.f.cli('audit-account-protection')

    def test_position_plans_cancel_while_collateral_and_risk_remain(self):
        counter,_,_=self.user('perp-counterparty')
        for token in (self.token,counter):
            self.credit(token,500);self.move(token,'futures',500)
        def order(t,side,price):
            return self.order(t,side,1,price,sym='SOL',venue='perp',leverage=10)
        order(self.token,'buy',100);order(counter,'sell',100)
        lot=self.f.api('/positions/risk?symbol=SOLUSDT',self.token)['selected']['id']
        plan=self.f.cmd(self.token,'position_exit',symbol='SOL',contract=lot,workingType='mark',sizeMode='fixed',quantity='.5',
            takeProfit={'trigger':'104','execution':'limit','price':'104'},stopLoss=None)['id']
        order(self.token,'buy',99)
        result=self.submit(self.proof('disable'))
        self.assertEqual((result['impact']['positions'],result['impact']['positionPlans'],result['impact']['orders']),(1,1,1))
        self.assertEqual(self.sql('SELECT state FROM contracts WHERE id=?',(lot,)),[('open',)])
        self.assertEqual(self.sql('SELECT state FROM exit_plans WHERE id=?',(plan,)),[('cancelled',)])
        self.assertEqual(self.sql("SELECT held FROM wallets WHERE uid=? AND wallet='futures' AND asset='USDT'",(self.uid,)),[(10*10**8,)])
        self.f.prices['SOL']=104
        self.wait_for(lambda:self.f.api('/market?venue=perp&symbol=SOL')['mark']['price']=='104')
        self.assertEqual(self.sql('SELECT order_id FROM exit_plans WHERE id=?',(plan,)),[(None,)])

    def test_mid_commit_failure_rolls_back_lock_refund_and_proof_then_retry(self):
        self.credit(self.token,100);self.move(self.token,'spot',100)
        order=self.order(self.token,'buy','.01',1950)['id']
        d=self.proof('disable')
        self.sql("""CREATE TRIGGER fixture_lock_failure BEFORE INSERT ON device_audit WHEN NEW.action='disable'
                    BEGIN SELECT RAISE(ABORT,'test unavailable audit'); END""")
        self.submit(d,want=500)
        self.assertEqual(self.sql('SELECT state FROM orders WHERE id=?',(order,)),[('open',)])
        self.assertEqual(self.wallet(self.token,'spot',field='held'),Decimal('19.5'))
        self.assertEqual(self.sql('SELECT COUNT(*) FROM account_protection_cases'),[(0,)])
        self.sql('DROP TRIGGER fixture_lock_failure')
        self.assertEqual(self.submit(d)['impact']['orders'],1)
        self.assertEqual(self.sql('SELECT state FROM orders WHERE id=?',(order,)),[('cancelled',)])
