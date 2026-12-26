"""SOL withdrawal authorization, canonical evidence and in-flight nonce reservations through the public API."""
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import hashlib
import json
import os
import re
import sqlite3
import subprocess
import uuid

from fixture import BIN
from native_fixture import ALPHABET, NativeFixture, SOL_GENESIS, SYSTEM, addr, b58
from run_sol_withdrawals import authorized
from test_c2c_express import ExpressCase


def decode58(s):
    n=0
    for c in s:
        n=n*58+ALPHABET.index(c)
    return bytes(len(s)-len(s.lstrip('1')))+n.to_bytes((n.bit_length()+7)//8,'big')


class SolNode(NativeFixture):
    def __init__(self,f):
        seed=os.urandom(32)
        node_script="""const c=require('node:crypto'), f=require('node:fs'), seed=f.readFileSync(0);
        const k=c.createPrivateKey({type:'pkcs8',format:'der',key:Buffer.concat([Buffer.from('302e020100300506032b657004220420','hex'),seed])});
        process.stdout.write(c.createPublicKey(k).export({type:'spki',format:'der'}).subarray(-32));"""
        pub=subprocess.check_output(['node','-e',node_script],input=seed)
        self.hot=b58(pub);self.hot_key=f.path/'fixture-sol.json'
        fd=os.open(self.hot_key,os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600)
        with os.fdopen(fd,'w') as out:json.dump(list(seed+pub),out)
        self.nonces=[addr('SOL','nonce'+str(k)) for k in range(2)]
        self.nonce={key:addr('SOL',key) for key in self.nonces}
        self.rate=5000;self.rates={};self.balance=4_000_000_000;self.sent={};self.payouts={};self.history={a:[] for a in self.nonces}
        self.hidden=False;self.bad_balance=False;self.no_block_member=False
        f.env.update(EXCHANGE_SOL_PAYOUT_ADDRESS=self.hot,EXCHANGE_SOL_PAYOUT_NONCE_ACCOUNTS=','.join(self.nonces),
                     EXCHANGE_SOL_PAYOUT_MAX_FEE_LAMPORTS='9000',EXCHANGE_WITHDRAW_SOL_FEE='.001')
        super().__init__(f)

    def account(self,a):
        if a==self.hot:
            data=b'';balance=self.balance
        elif a in self.nonce:
            fee=self.rates.get(a,self.rate)
            data=(1).to_bytes(4,'little')*2+decode58(self.hot)+decode58(self.nonce[a])+fee.to_bytes(8,'little')
            balance=2_000_000
        else:return None
        return dict(owner=SYSTEM,executable=False,lamports=balance,data=[base64.b64encode(data).decode(),'base64'])

    def response(self,n,m,args):
        if n!='SOL' or n in self.offline:return super().response(n,m,args)
        ctx={'slot':self.heights['SOL']}
        if m=='getMinimumBalanceForRentExemption':return 890880
        if m=='getMultipleAccounts':return dict(context=ctx,value=[self.account(a) for a in args[0]])
        if m=='getAccountInfo':return dict(context=ctx,value=self.account(args[0]))
        if m=='getBalance':return dict(context=ctx,value=self.account(args[0])['lamports'] if self.account(args[0]) else 0)
        if m=='sendTransaction':
            tx=base64.b64decode(args[0],validate=True);sig=b58(tx[1:65]);self.sent[sig]=args[0];return sig
        if m=='getTransaction' and args[0] in self.payouts:
            t=self.payouts[args[0]]
            if self.hidden:return None
            t=json.loads(json.dumps(t))
            if self.bad_balance:t['meta']['postBalances'][0]+=1
            return t
        if m=='getBlock' and args[1].get('transactionDetails')=='signatures':
            return dict(blockhash=self.block_hash(n,args[0]),signatures=[] if self.no_block_member else
                [sig for sig,r in self.payouts.items() if r['slot']==args[0]])
        if m=='getSignaturesForAddress' and args[0] in self.history:
            data=self.history[args[0]];before=args[1].get('before')
            if before:
                idx=next((i for i,r in enumerate(data) if r['signature']==before),len(data))
                data=data[idx+1:]
            return data[:args[1]['limit']]
        return super().response(n,m,args)

    def finalize(self,pkg,signed,*,failed=False,advance=True,noise=0):
        i=pkg['intent'];sig=signed['txHash'];pay=i['action']=='pay'
        with self.lock:
            self.heights['SOL']+=1;slot=self.heights['SOL']
            before=[self.balance,2_000_000]+([0] if pay else [])+[1,1]
            after=before.copy();after[0]-=int(i['feeLamports'])
            if pay and not failed:
                amount=int(Decimal(i['amount'])*10**9)
                after[0]-=amount;after[2]+=amount
            error={'InstructionError':[1,{'Custom':1}]} if failed else None
            self.balance=after[0]
            row=dict(slot=slot,version='legacy',transaction=[signed['raw'],'base64'],
                meta=dict(err=error,fee=int(i['feeLamports']),preBalances=before,postBalances=after))
            self.payouts[sig]=row
            self.history[i['nonceAccount']].insert(0,dict(signature=sig,slot=slot))
            if advance:self.nonce[i['nonceAccount']]=addr('SOL',sig)
            for _ in range(noise):self.history[i['nonceAccount']].insert(0,dict(signature=b58(os.urandom(64)),slot=slot))
        return sig


class SolWithdrawals(ExpressCase):
    def setUp(self):
        super().setUp()
        self.node=SolNode(self.f);self.addCleanup(self.node.close)
        (self.f.path/'approval.pub').write_bytes(subprocess.check_output([BIN,'withdrawal-approval-key'],env=self.f.env))
        self.a,self.uid,self.dest,self.deposit=self.funded('sol-a')
        self.b,self.bid,self.other,self.bdeposit=self.funded('sol-b')

    def funded(self,label):
        t,uid,_=self.user(label)
        deposit=self.node.assign(self,t,'SOL',uid);sig=self.node.create('SOL',deposit,1_000_000_000,auto=False)
        self.f.verify(t,'SOL',sig)
        return t,uid,addr('SOL',str(uuid.uuid4())),deposit

    def request(self,t=None,dest=None,amount='.12'):
        return authorized(self,t or self.a,dest or self.dest,str(Decimal(amount)))

    def action(self,wid,op,body,t=None,want=200):
        return self.f.api('/withdrawals/'+wid+'/'+op,t or self.admin,body,want=want)

    def approve(self,wid,action='approve',revision=0,want=200):
        return self.action(wid,'prepare',dict(action=action,revision=revision,reason='本地回归'),want=want)

    def sign(self,pkg,*,expect=True,pin=None,genesis=None):
        path=self.f.path/(str(uuid.uuid4())+'.json');path.write_text(json.dumps(pkg))
        env=self.f.env if genesis is None else {**self.f.env,'EXCHANGE_SOL_SIGNER_GENESIS':genesis}
        p=subprocess.run([BIN,'sign-withdrawal',path,self.node.hot_key,pin or self.f.path/'approval.pub'],env=env,capture_output=True,text=True)
        self.assertEqual(p.returncode==0,expect)
        if expect:return json.loads(p.stdout)

    def attach(self,wid,sig,want=200):
        return self.action(wid,'signed',{'revision':sig['revision'],'raw':sig['raw']},want=want)

    def detail(self,wid,t=None):
        return self.f.api('/withdrawals/'+wid,t or self.admin)

    def note(self,wid,text):
        self.wait_for(lambda:any(text in r.get('nodeNote','') for r in self.detail(wid)['attempts']),20)

    def result(self,wid,state):
        self.wait_for(lambda:self.detail(wid)['item']['state']==state)
        return self.detail(wid)['item']

    def test_authorization_ownership_device_private_pin_and_custody_provenance(self):
        route=next(r for r in self.f.api('/withdrawals',self.a)['options'] if r['network']=='SOL')
        self.assertEqual((route['enabled'],route['decimals'],route['fee']),(True,8,'0.001'))
        for bad in (self.deposit,self.node.hot,*self.node.nonces,SYSTEM,'short'):
            self.f.api('/withdrawals/challenge',self.a,dict(network='SOL',asset='SOL',amount='.12',fee='.001',address=bad),uuid.uuid4().hex,want=422)
        w=self.request()
        self.f.api('/withdrawals/'+w,self.b,want=403)
        self.f.api('/withdrawals/'+w+'/intent',self.a,want=403)
        self.f.api('/withdrawals/'+w+'/prepare',self.support,dict(action='approve',revision=0),want=403)
        self.f.api('/withdrawals/'+w+'/prepare',self.admin,dict(action='approve',revision=0),device='f'*64,want=401)
        self.node.wrong.add('SOL');self.approve(w,want=(422,503));self.node.wrong.clear()
        self.node.rate=10000;self.approve(w,want=503);self.node.rate=5000
        p=self.approve(w);s=self.sign(p)
        self.sign({**p,'unsignedMessage':p['unsignedMessage'][:-4]},expect=False)
        self.sign(p,expect=False,genesis=addr('SOL','different-genesis'))
        self.node.hot_key.chmod(0o644)
        try:self.sign(p,expect=False)
        finally:self.node.hot_key.chmod(0o600)
        raw=bytearray(base64.b64decode(s['raw']));raw[-1]^=1
        self.attach(w,{**s,'raw':base64.b64encode(raw).decode()},want=422)
        for address in (self.dest,self.node.hot,*self.node.nonces):
            proc=subprocess.run([BIN,'add-address','SOL',address],env=self.f.env,capture_output=True)
            self.assertNotEqual(proc.returncode,0)
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=True,reason='资金复核')
        self.attach(w,s,want=403)
        void=self.approve(w,'void',1);out=self.sign(void);self.attach(w,out)
        self.node.finalize(void,out);self.result(w,'refunded')
        self.assertEqual(self.wallet(self.a,'funding','SOL'),1)
        self.f.cli('audit-withdrawals')

    def test_inclusion_balances_and_nonce_must_all_match_before_financial_finality(self):
        w=self.request();p=self.approve(w);s=self.sign(p)
        with ThreadPoolExecutor(5) as pool:
            replies=list(pool.map(lambda _:self.attach(w,s),range(5)))
        self.assertTrue(all(r['txHash']==s['txHash'] for r in replies))
        self.wait_for(lambda:s['txHash'] in self.node.sent)
        self.node.no_block_member=True;self.node.finalize(p,s,advance=False)
        self.note(w,'规范区块中')
        self.node.bad_balance=True;self.node.no_block_member=False;self.note(w,'余额变化')
        self.node.bad_balance=False;self.note(w,'仍可能授权支付')
        self.assertEqual(self.wallet(self.a,'withdrawal','SOL','held'),Decimal('.121'))
        self.node.nonce[p['intent']['nonceAccount']]=addr('SOL','next')
        result=self.result(w,'done')
        self.assertEqual((result['networkFee'],result['networkFeeUnit'],result['finalRevision']),('5000','lamports',1))
        self.assertEqual(self.f.api('/withdrawals?reference='+s['txHash'],self.a)['items'][0]['id'],w)
        self.assertEqual(self.f.api('/withdrawals?reference='+s['txHash'],self.b)['items'],[])
        self.f.cli('verify-sol-withdrawal',w);self.f.cli('audit-withdrawals')
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('UPDATE sol_payouts SET network_fee=4999 WHERE wid=?',(w,))
        self.assertEqual(self.f.api('/withdrawals/reconciliation',self.admin)['summary']['mismatches'],1)

    def test_original_payment_wins_after_void_even_without_attached_signature_across_history_pages(self):
        w=self.request();p=self.approve(w);s=self.sign(p)
        void=self.approve(w,'void',1);self.assertEqual(p['intent']['durableNonce'],void['intent']['durableNonce'])
        self.assertNotEqual(p['signingHash'],void['signingHash'])
        self.attach(w,s,want=422)
        self.node.hidden=True;self.node.finalize(p,s,noise=30)
        self.note(w,'等待核实')
        self.assertEqual(self.wallet(self.a,'withdrawal','SOL','held'),Decimal('.121'))
        self.f.stop();self.node.hidden=False;self.f.start()
        fin=self.result(w,'done')
        self.assertEqual((fin['revision'],fin['finalRevision'],fin['txHash']),(2,1,s['txHash']))
        self.assertEqual(self.wallet(self.a,'funding','SOL'),Decimal('.879'))
        self.assertGreaterEqual(self.node.calls['SOL','getSignaturesForAddress'],2)
        self.f.cli('audit-withdrawals')

    def test_concurrent_approvals_reserve_source_budget_and_serialize_nonce_ownership(self):
        self.node.balance=200_000_000
        wa,wb=self.request(),self.request(self.b,self.other)
        with ThreadPoolExecutor(2) as pool:
            replies=list(pool.map(lambda w:self.approve(w,want=(200,422)),[wa,wb]))
        self.assertEqual(sum('approval' in x for x in replies),1)
        self.node.balance=500_000_000
        index=next(k for k,r in enumerate(replies) if 'approval' not in r)
        replies[index]=self.approve((wa,wb)[index])
        self.assertEqual({p['intent']['nonceAccount'] for p in replies},set(self.node.nonces))
        self.assertEqual(self.wallet(self.a,'withdrawal','SOL','held'),Decimal('.121'))
        self.f.cli('audit-withdrawals')
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("UPDATE sol_payout_versions SET message_hash='damaged' WHERE wid=?",(wa,))
        self.assertEqual(self.f.api('/withdrawals/reconciliation',self.admin)['summary']['mismatches'],1)

    def test_exact_source_balance_selects_the_affordable_nonce(self):
        self.node.balance=120_000_000
        self.node.rates[self.node.nonces[1]]=0
        w=self.request();p=self.approve(w)
        self.assertEqual((p['intent']['nonceAccount'],p['intent']['feeLamports']),(self.node.nonces[1],'0'))
        signature=self.sign(p);self.attach(w,signature)
        self.node.finalize(p,signature)
        self.assertEqual(self.result(w,'done')['networkFee'],'0')
        self.assertEqual(self.node.balance,0)
        self.f.cli('audit-withdrawals')

    def test_finalized_fee_zero_and_confirmed_branch_change_guard_settled_assets(self):
        self.node.rate=0
        w=self.request();p=self.approve(w);s=self.sign(p);self.attach(w,s)
        self.node.finalize(p,s);r=self.result(w,'done')
        self.assertEqual(r['networkFee'],'0')
        self.f.cli('audit-withdrawals')
        self.node.forks['SOL',r['block']]=addr('SOL','confirmed-branch-changed')
        self.wait_for(lambda:self.detail(w)['item']['chainHold'],46)
        self.assertTrue(self.me(self.a)['user']['frozen'])
        self.assertEqual(self.f.api('/withdrawals/reconciliation',self.admin)['summary']['mismatches'],1)

        original=self.node.payouts[s['txHash']]
        # A contradictory canonical outcome must keep both the asset and owner protected.
        import copy
        divergent=copy.deepcopy(original)
        divergent['meta']['err']={'InstructionError':[1,{'Custom':1}]}
        divergent['meta']['postBalances']=divergent['meta']['preBalances'].copy()
        self.node.payouts[s['txHash']]=divergent
        self.note(w,'结果与原结算不同')
        self.assertTrue(self.detail(w)['item']['chainHold'])
        self.node.payouts[s['txHash']]=original
        self.wait_for(lambda:not self.detail(w)['item']['chainHold'],40)
        self.wait_for(lambda:not self.me(self.a)['user']['frozen'])
        self.assertEqual(self.wallet(self.a,'funding','SOL'),Decimal('.879'))
        self.assertEqual(self.detail(w)['item']['blockHash'],self.node.block_hash('SOL',r['block']))
        self.f.cli('verify-sol-withdrawal',w);self.f.cli('audit-withdrawals')
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT same_outcome FROM sol_payout_rechecks ORDER BY seq').fetchall(),[(0,),(1,)])
            self.assertEqual(db.execute("SELECT COUNT(*) FROM movements WHERE reason='链上提币最终到账' AND ref=?",(w,)).fetchone(),(1,))

    def test_rotated_custody_cannot_return_as_an_external_deposit_and_labs_reject_other_ledgers(self):
        old=self.node.hot
        self.f.stop()
        self.f.env['EXCHANGE_SOL_PAYOUT_ADDRESS']=addr('SOL','new-hot-wallet')
        self.f.start()
        self.assertEqual(self.f.api('/health')['mode'],'platform')
        for source in (old,*self.node.nonces):
            tx=self.node.create('SOL',self.deposit,200_000_000,source=source,auto=False)
            self.f.verify(self.a,'SOL',tx,want=422)
        self.assertEqual(self.wallet(self.a,'funding','SOL'),1)
        for genesis in (SOL_GENESIS,'EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG','4uhcVJyU9pJkvQyS88uRDiswHXSCkY3zQawwpjk2NsNY',addr('SOL','lab-genesis')):
            trial=subprocess.run([BIN,'add-sol-lab-address',self.other],env={**self.f.env,'EXCHANGE_SOL_LAB_DB':str(self.f.db),'EXCHANGE_SOL_LAB_GENESIS':genesis},capture_output=True,timeout=6)
            self.assertNotEqual(trial.returncode,0)
        self.assertEqual(self.f.api('/health')['mode'],'platform')

    def test_new_recipient_rent_minimum_and_ledger_write_failure_leave_the_reservation_intact(self):
        self.f.api('/withdrawals/challenge',self.a,dict(network='SOL',asset='SOL',address=self.dest,amount='.0001',fee='.001'),uuid.uuid4().hex,want=422)
        self.assertEqual(self.wallet(self.a,'funding','SOL'),1)
        self.assertEqual(self.f.api('/withdrawals',self.a)['items'],[])
        w=self.request(self.b,self.other)
        p=self.approve(w);signed=self.sign(p);self.attach(w,signed)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("""CREATE TRIGGER fail_sol_fixture BEFORE INSERT ON movements WHEN NEW.reason='链上提币最终到账'
                BEGIN SELECT RAISE(ABORT,'test ledger temporarily unavailable'); END""")
        self.node.finalize(p,signed)
        self.note(w,'数据库')
        self.assertEqual(self.detail(w)['item']['state'],'broadcast')
        self.assertEqual(self.wallet(self.b,'withdrawal','SOL','held'),Decimal('.121'))
        self.f.cli('audit-withdrawals')
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('DROP TRIGGER fail_sol_fixture')
        self.result(w,'done');self.f.cli('audit-withdrawals')

    def test_source_balance_is_private_atomic_and_rebuilt_for_an_existing_inflight_approval(self):
        self.f.api('/withdrawals/sol-custody',self.a,want=403)
        self.f.api('/withdrawals/sol-custody',self.support,want=403)
        stats=lambda:self.f.api('/withdrawals/sol-custody',self.admin)
        self.assertEqual((stats()['balanceLamports'],stats()['pending']),('4000000000',0))
        w=self.request();p=self.approve(w)
        current=stats()
        self.assertEqual((current['reservedLamports'],current['remainingLamports'],current['unreservedNonces']),('120005000','3879995000',1))
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DROP TABLE sol_source_reserves')
        self.f.start()
        self.assertEqual(stats()['reservedLamports'],'120005000')
        self.node.balance=90000000
        self.assertEqual((stats()['remainingLamports'],stats()['shortfallLamports']),('0','30005000'))
        self.node.balance=4000000000
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('UPDATE sol_source_reserves SET lamports=lamports-1')
        self.assertEqual(self.f.api('/withdrawals/reconciliation',self.admin)['summary']['mismatches'],1)
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute('UPDATE sol_source_reserves SET lamports=lamports+1')
        signed=self.sign(p);self.attach(w,signed);self.node.finalize(p,signed)
        self.result(w,'done')
        self.assertEqual((stats()['reservedLamports'],stats()['pending'],stats()['unreservedNonces']),('0',0,2))
        self.f.cli('audit-withdrawals')
