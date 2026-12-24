import json,re,os,sqlite3,threading,time,unittest,uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from pathlib import Path
from fixture import Instance
from native_fixture import NativeFixture
from payout_fixture import PayoutRPC,VECTORS,SOURCE,DEST
from test_platform import PlatformCase

class Withdrawals(PlatformCase):
    @classmethod
    def setUpClass(cls):pass
    def setUp(self):
        self.f=Instance().__enter__();self.native=NativeFixture(self.f);self.node=PayoutRPC(self.f,self.native)
        self.addCleanup(self.node.close);self.addCleanup(self.native.close);self.addCleanup(self.f.__exit__,None,None,None)
        self.admin=self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        self.support=self.f.api('/login',data=self.f.staff['客服坐席'])['token']
        self.user1,self.uid,self.credentials=self.user('payout')
        self.credit(self.user1,80,net='TRC20')
    def term(self,asset='USDT'):
        return dict(asset=asset,network='BSC' if asset=='BNB' else 'ERC20',address=DEST,amount='12.345678' if asset=='USDT' else '0.125',fee={'USDT':'0.5','ETH':'0.001','BNB':'0.0005'}[asset])
    def challenge(self,token=None,asset='USDT',key=None,want=200,**override):
        return self.f.api('/withdrawals/challenge',token or self.user1,{**self.term(asset),**override},key or uuid.uuid4().hex,want=want)
    def proof(self,r):
        letter=(self.f.path/'mailbox'/(r['challenge']+'.eml')).read_text()
        self.assertIn(r['item']['address'],letter);self.assertIn(r['item']['amount'],letter)
        return {'challenge':r['challenge'],'code':re.search(r'验证码 (\d{8})',letter).group(1)}
    def action(self,r,path,body=None,t=None,want=200):
        return self.f.api('/withdrawals/'+r['id']+('/'+path if path else ''),t or self.admin,body,want=want)
    def submitted(self,asset='USDT'):
        if asset=='ETH':self.credit(self.user1,1,native=True)
        if asset=='BNB':
            a=self.native.assign(self,self.user1,'BSC',self.uid);tx=self.native.create('BSC',a,10**18,auto=False)
            self.assertEqual(self.f.verify(self.user1,'BSC',tx)['amount'],'1')
        r=self.challenge(asset=asset)
        return self.action(r['item'],'confirm',self.proof(r),self.user1)
    def approve(self,r,kind='approve',rev=0):
        return self.action(r,'prepare',{'action':kind,'revision':rev,'reason':'用户申请安全复核'})
    def attach(self,r,asset='USDT',kind='pay',rev=1,want=200):
        return self.action(r,'signed',{'revision':rev,'raw':VECTORS['asset'][asset][kind]['raw']},want=want)
    def done(self,r,state):
        self.wait_for(lambda:self.action(r,'',t=self.user1)['item']['state']==state,15)
    def test_bound_email_reservation_replay_privacy_and_parallel_writes(self):
        key=uuid.uuid4().hex;r=self.challenge(key=key);self.assertEqual(self.challenge(key=key)['challenge'],r['challenge'])
        self.challenge(key=key,amount='11',want=422);self.challenge(want=429)
        other,_,_=self.user('other');self.action(r['item'],'',t=other,want=403);self.f.api('/withdrawals/staff',self.support,want=403)
        self.action(r['item'],'confirm',{'challenge':r['challenge'],'code':'wrong'},self.user1,422)
        proof=self.proof(r)
        with ThreadPoolExecutor(10) as pool:
            values=list(pool.map(lambda _:self.action(r['item'],'confirm',proof,self.user1),range(20)))
        self.assertTrue(all(i['state']=='review' for i in values))
        self.assertEqual(self.wallet(self.user1),Decimal('67.154322'))
        self.assertEqual(self.wallet(self.user1,'withdrawal',field='held'),Decimal('12.845678'))
        self.action(r['item'],'decision',{'action':'cancel'},other,422)
        self.action(r['item'],'decision',{'action':'cancel'},self.user1)
        self.action(r['item'],'decision',{'action':'cancel'},self.user1)
        self.assertEqual(self.wallet(self.user1),80)
        self.assertEqual(self.challenge(key=key)['item']['state'],'cancelled')
        self.assertTrue(all('raw' not in i for i in self.f.api('/withdrawals',self.user1)['items']))
    def test_personal_limit_rechecked_after_email_including_fee(self):
        from test_outbound import apply, summary
        token=self.user1
        proposal=self.challenge()
        proof=self.proof(proposal)
        apply(self.f,token,'12.84567799')
        self.action(proposal['item'],'confirm',proof,token,422)
        self.assertEqual(self.wallet(token),80)
        self.assertEqual(summary(self.f,token)['held'],'0')
        self.assertEqual(self.f.api('/staff/ledger/audit',self.admin)['outboundEvents'],0)

    def test_lock_between_administrator_review_and_signing_allows_safe_cancel(self):
        from test_outbound import apply, summary
        token=self.user1
        apply(self.f,token,'12.845678')
        proposal=self.submitted()
        self.assertEqual(summary(self.f,token)['remaining'],'0')
        self.approve(proposal)
        apply(self.f,token,action='lock',days=1)
        self.attach(proposal,want=422)
        self.assertEqual(self.action(proposal,'',t=token)['item']['state'],'sign')
        self.approve(proposal,kind='void',rev=1)
        self.attach(proposal,kind='void',rev=2)
        self.assertEqual(summary(self.f,token)['held'],'12.845678')
        self.assertEqual(self.wallet(token),Decimal('67.154322'))
        self.node.mine('USDT','void')
        self.done(proposal,'refunded')
        self.assertEqual(summary(self.f,token)['remaining'],'12.845678')
        self.assertEqual(self.wallet(token),80)
        self.f.cli('audit-wallets')

    def test_email_wrong_attempts_cooldown_and_disabled_route(self):
        r=self.challenge()
        for _ in range(5):self.action(r['item'],'confirm',{'challenge':r['challenge'],'code':'bad'},self.user1,422)
        self.action(r['item'],'confirm',self.proof(r),self.user1,422)
        self.assertEqual(self.wallet(self.user1),80)
        device=uuid.uuid4().hex+uuid.uuid4().hex
        q=self.f.email_proof('device',self.credentials,device)
        new=self.f.api('/login',data={**self.credentials,**q},device=device)['token']
        self.f.api('/withdrawals',self.user1,want=401)
        self.assertGreater(self.f.api('/withdrawals',new,device=device)['cooldownUntil'],time.time()+86380)
        self.f.api('/withdrawals/challenge',new,self.term(),uuid.uuid4().hex,want=422,device=device)
        self.f.stop();self.f.env.pop('EXCHANGE_WITHDRAW_USDT_ERC20_FEE');self.f.start()
        cfg=self.f.api('/withdrawals',new,device=device)['options']
        self.assertFalse(next(i['enabled'] for i in cfg if i['asset']=='USDT'))
    def test_input_quote_custody_price_cap_and_roles(self):
        for override in [{'amount':'12.1234567'},{'fee':'0'},{'address':SOURCE},{'address':'0x'+'0'*40},{'network':'BTC'},{'address':'0x5AAeb6053F3E94C9b9A09f33669435E7Ef1BeAed'}]:
            self.challenge(want=(422,503),**override)
        self.credit(self.user1,1,native=True);a=next(i['address'] for i in self.me(self.user1)['addresses'] if i['network']=='ERC20')
        self.challenge(address=a,want=422)
        cross=self.native.assign(self,self.user1,'BSC',self.uid);self.challenge(address=cross,want=422)
        r=self.submitted()
        for token in (self.user1,self.support):self.action(r,'prepare',{'action':'approve','revision':0},token,403)
        self.node.bad_chain='0x5';self.action(r,'prepare',{'action':'approve','revision':0},want=422)
        self.node.bad_chain=None;self.node.price=99_000_000_000;self.action(r,'prepare',{'action':'approve','revision':0},want=422)
        self.assertEqual(self.action(r,'decision',{'action':'decline','reason':'核对后退回'})['state'],'declined')
        self.assertEqual(self.wallet(self.user1),80)
    def test_signed_erc20_exact_transfer_finality_ambiguous_send_and_restart(self):
        r=self.submitted();pkg=self.approve(r);self.assertEqual(pkg['intent']['nonce'],7);self.assertEqual(pkg['transaction']['chainId'],'0x1')
        for wrong in ['wrongNonce','wrongChain','wrongSigner','wrongTarget']:self.attach(r,kind=wrong,want=422)
        self.node.silence_send=True;self.attach(r);self.attach(r)
        self.wait_for(lambda:len(self.node.sent)>0)
        self.action(r,'decision',{'action':'decline','reason':'广播结果未知'},want=422)
        h=self.node.mine('USDT',final=False);time.sleep(3.3);self.assertEqual(self.action(r,'')['item']['state'],'broadcast')
        self.node.final=self.node.height;receipt=self.node.receipts[h];receipt['logs'][0]['data']='0x'+format(1,'064x')
        self.wait_for(lambda:'到账额' in self.action(r,'')['attempts'][0]['nodeNote'])
        self.assertEqual(self.wallet(self.user1,'withdrawal',field='held'),Decimal('12.845678'))
        receipt['logs'][0]['data']='0x'+format(12345678,'064x')
        self.f.stop();self.f.start();self.done(r,'done')
        self.assertEqual([w['id'] for w in self.f.api('/withdrawals/staff?reference='+h,self.admin)['items']],[r['id']])
        self.assertEqual(self.f.api('/withdrawals?reference='+r['id'],self.support)['items'],[])
        out=self.action(r,'',t=self.user1)['item'];self.assertEqual((out['txHash'],out['networkFeeWei']),(h,str(21000*2_000_000_000)))
        self.assertEqual(self.wallet(self.user1,'withdrawal',field='held'),0)
        self.assertEqual(self.attach(r)['state'],'done')
    def test_bsc_signed_native_and_failed_transaction_full_refund(self):
        r=self.submitted('BNB');self.assertEqual(self.approve(r)['transaction']['chainId'],'0x38')
        self.attach(r,'BNB');self.node.mine('BNB',success=False);self.done(r,'refunded')
        self.assertEqual(self.wallet(self.user1,asset='BNB'),1)
    def test_restored_device_can_withdraw_only_after_its_48_hour_window(self):
        from run_account_protection import advance_fixture_clock,expire_fixture_hold
        other=uuid.uuid4().hex+uuid.uuid4().hex
        form={'purpose':'disable','email':self.credentials['email'],**self.f.email_proof('disable',self.credentials,other)}
        self.f.api('/auth/protection',data=form,device=other)
        advance_fixture_clock(self.f,self.uid)
        password=uuid.uuid4().hex
        restore={'purpose':'restore','email':self.credentials['email'],'password':password,**self.f.email_proof('restore',self.credentials,other)}
        self.f.api('/auth/protection',data=restore,device=other)
        fresh=self.f.api('/login',data={**self.credentials,'password':password},device=other)['token']
        nonce=uuid.uuid4().hex
        result=self.f.api('/withdrawals/challenge',fresh,self.term(),nonce,422,other)
        self.assertIn('保护期',result['error'])
        expire_fixture_hold(self.f,self.uid)
        r=self.f.api('/withdrawals/challenge',fresh,self.term(),nonce,device=other)
        accepted=self.f.api('/withdrawals/'+r['item']['id']+'/confirm',fresh,self.proof(r),device=other)
        self.assertEqual(accepted['state'],'review')
        self.f.cli('audit-withdrawals')
        self.f.cli('audit-account-protection')

    def test_emergency_disable_refunds_review_and_keeps_issued_chain_intent_held(self):
        pending=self.submitted()
        time.sleep(46)  # Observe the ordinary withdrawal email resend interval.
        issued=self.submitted('ETH')
        self.approve(issued)
        device=uuid.uuid4().hex+uuid.uuid4().hex
        form={'purpose':'disable','email':self.credentials['email'],**self.f.email_proof('disable',self.credentials,device)}
        r=self.f.api('/auth/protection',data=form,device=device)
        self.assertEqual((r['impact']['withdrawalsReturned'],r['impact']['withdrawalsInFlight']),(1,1))
        self.assertEqual(r['impact']['returned'],[{'asset':'USDT','amount':'12.845678'}])
        self.assertEqual(self.action(pending,'')['item']['state'],'cancelled')
        self.assertEqual(self.action(issued,'')['item']['state'],'sign')
        refs=self.f.api('/auth/protection/funds?case='+r['id'],self.admin)['items']
        self.assertEqual({i['id']:(i['before'],i['state']) for i in refs},{pending['id']:('review','cancelled'),issued['id']:('sign','sign')})
        self.action(issued,'prepare',{'action':'bump','revision':1},want=403)
        self.approve(issued,'void',1)
        self.attach(issued,'ETH','void',2)
        self.node.mine('ETH','void')
        self.wait_for(lambda:self.action(issued,'')['item']['state']=='refunded',15)
        self.action(issued,'',t=self.user1,want=401)
        self.f.cli('audit-withdrawals')
        self.f.cli('audit-account-protection')
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("UPDATE account_protection_cases SET impact=json_set(impact,'$.returned[0].amount','0') WHERE uid=?",(self.uid,))
        self.assertGreater(self.f.api('/staff/account-protection/audit',self.admin)['mismatches'],0)

    def test_frozen_user_void_and_old_hash_stays_observable(self):
        r=self.submitted('ETH');self.approve(r);self.attach(r,'ETH')
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=True,reason='资金复核')
        self.action(r,'prepare',{'action':'bump','revision':1},want=403)
        pkg=self.approve(r,'void',1);self.assertEqual(pkg['transaction']['to'],SOURCE)
        self.attach(r,'ETH','void',2);self.node.mine('ETH','void');self.done(r,'refunded')
        self.assertEqual(self.wallet(self.user1,asset='ETH'),1)
    def test_external_older_signature_wins_replacement_nonce(self):
        r=self.submitted('ETH');p=self.approve(r);second=self.approve(r,'bump',1)
        self.assertEqual(p['intent']['nonce'],second['intent']['nonce']);self.attach(r,'ETH','bump',2)
        self.attach(r,'ETH','pay',1);h=self.node.mine('ETH');self.done(r,'done')
        self.assertEqual(self.action(r,'')['item']['txHash'],h);self.assertEqual(self.wallet(self.user1,asset='ETH'),Decimal('0.874'))
        self.assertNotIn(VECTORS['asset']['ETH']['pay']['raw'],self.node.sent)
    def test_approval_rechecks_after_node_call_and_releases_writer(self):
        r=self.submitted();start,go=threading.Event(),threading.Event();self.node.estimate_gate=(start,go)
        with ThreadPoolExecutor(1) as p:
            waiting=p.submit(self.action,r,'prepare',{'action':'approve','revision':0},self.admin,422)
            try:
                self.assertTrue(start.wait(4));self.action(r,'decision',{'action':'cancel'},self.user1)
                self.move(self.user1,'spot',20)
            finally:go.set()
            waiting.result()
        self.assertEqual(self.action(r,'')['item']['state'],'cancelled')

    def test_reconcile_detects_wrong_journal_fee_and_signature_evidence(self):
        import subprocess
        r=self.submitted('ETH');pkg=self.approve(r);self.attach(r,'ETH');self.node.mine('ETH');self.done(r,'done')
        before=self.f.api('/withdrawals/reconciliation',self.admin)['summary']
        self.assertEqual(before['paid'],{'ETH':'0.125'});self.assertEqual(before['mismatches'],0)
        self.f.api('/withdrawals/reconciliation',self.support,want=403)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("UPDATE withdrawal_intents SET raw='0x00' WHERE wid=?",(r['id'],))
            db.execute("UPDATE wallets SET free=free+1 WHERE wallet='withdrawal_fees' AND asset='ETH'")
        report=self.f.api('/withdrawals/reconciliation',self.admin)
        self.assertEqual({i['check'] for i in report['issues']},{'settled_proof','wallet'})
        cp=subprocess.run([os.environ['EXCHANGE_TEST_SERVER'],'audit-withdrawals'],env=self.f.env,capture_output=True)
        self.assertNotEqual(cp.returncode,0);self.assertEqual(json.loads(cp.stdout.splitlines()[-1])['mismatches'],2)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("UPDATE withdrawal_intents SET raw=? WHERE wid=?",(VECTORS['asset']['ETH']['pay']['raw'],r['id']))
            db.execute("UPDATE wallets SET free=free-1 WHERE wallet='withdrawal_fees' AND asset='ETH'")
    def test_pinned_offline_signer_rejects_tampered_package_and_foreign_pin(self):
        import subprocess,socket,socketserver
        r=self.submitted('ETH');pkg=self.approve(r);binary=os.environ['EXCHANGE_TEST_SERVER']
        pin=self.f.path/'approval.pub';pin.write_bytes(subprocess.check_output([binary,'withdrawal-approval-key'],env=self.f.env))
        doc=self.f.path/'approval.json';path=str(self.f.path/'clef.ipc');calls=[]
        raw=VECTORS['asset']['ETH']['pay']['raw']
        class Handler(socketserver.StreamRequestHandler):
            def handle(self):
                q=json.loads(self.rfile.readline());calls.append(q)
                self.wfile.write(json.dumps({'jsonrpc':'2.0','id':1,'result':{'raw':raw}}).encode()+b'\n')
        server=socketserver.UnixStreamServer(path,Handler);thread=threading.Thread(target=server.serve_forever,daemon=True);thread.start()
        def run(body,key):
            doc.write_text(json.dumps(body))
            return subprocess.run([binary,'sign-withdrawal',str(doc),path,str(key)],capture_output=True,text=True,env={**self.f.env,'EXCHANGE_DB':str(self.f.path/'must-not-open.sqlite3')},timeout=4)
        try:
            other=self.f.path/'other.pub';other.write_text('01'*32)
            self.assertNotEqual(run(pkg,other).returncode,0)
            public=subprocess.run([binary,'sign-withdrawal',str(doc),'https://192.0.2.1',str(pin)],capture_output=True,text=True,timeout=2)
            self.assertNotEqual(public.returncode,0);self.assertIn('回环',public.stderr)
            tampered=json.loads(json.dumps(pkg));tampered['intent']['amount']='0.127'
            self.assertNotEqual(run(tampered,pin).returncode,0);self.assertEqual(calls,[])
            self.assertEqual(json.loads(run(pkg,pin).stdout)['txHash'],VECTORS['asset']['ETH']['pay']['hash'])
            self.assertEqual(calls[0]['params'],[pkg['transaction']]);self.assertFalse((self.f.path/'must-not-open.sqlite3').exists())
        finally:server.shutdown();server.server_close()
    def test_same_bytes_rebroadcast_after_restart_and_canonical_inclusion_required(self):
        r=self.submitted('ETH');self.approve(r);self.node.silence_send=True;self.attach(r,'ETH')
        self.wait_for(lambda:len(self.node.sent)==1);self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('UPDATE withdrawal_intents SET last_send=last_send-31 WHERE wid=?',(r['id'],))
        self.f.start();self.wait_for(lambda:len(self.node.sent)==2)
        self.assertEqual(self.node.sent,[VECTORS['asset']['ETH']['pay']['raw']]*2)
        h=self.node.mine('ETH');self.node.blocks[self.node.height]['transactions']=[]
        self.wait_for(lambda:'区块' in self.action(r,'')['attempts'][0]['nodeNote'])
        self.assertEqual(self.action(r,'')['item']['state'],'broadcast')
        self.node.blocks[self.node.height]['transactions']=[h];self.done(r,'done')
