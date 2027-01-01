"""Exercise native SOL on a disposable Agave validator with independent Solana CLI wallets."""
import json
import os
import random
import re
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
from urllib.request import ProxyHandler, Request, build_opener

from fixture import BIN, Instance
from test_platform import PlatformCase

LOCAL = build_opener(ProxyHandler({}))
LAMPORTS = 10**9


def until(fn, seconds=75):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        r = fn()
        if r:
            return r
        time.sleep(.3)
    raise AssertionError('Local validator or platform did not reach the expected final state')


def ports():
    for _ in range(100):
        base = random.randrange(19000, 59000)
        try:
            with ExitStack() as stack:
                for port in range(base, base+55):
                    for kind in (socket.SOCK_STREAM, socket.SOCK_DGRAM):
                        stack.enter_context(socket.socket(socket.AF_INET,kind)).bind(('127.0.0.1',port))
            return base
        except OSError:
            continue
    raise RuntimeError('No free loopback range for the test validator')


class Validator:
    def __init__(self, folder, nonce_count=2):
        self.folder = Path(folder)
        self.bin = Path(os.environ['SOLANA_BIN_DIR']) if 'SOLANA_BIN_DIR' in os.environ else Path(shutil.which('solana-test-validator') or '/missing/validator').parent
        self.payer, mint = self.key('mint')
        base = ports()
        self.url = 'http://127.0.0.1:'+str(base)
        self.open_log = (self.folder/'validator.log').open('wb')
        self.proc = subprocess.Popen([self.bin/'solana-test-validator', '--ledger', self.folder/'ledger',
            '--bind-address', '127.0.0.1', '--rpc-port', str(base), '--faucet-port', str(base+2),
            '--gossip-port', str(base+3), '--dynamic-port-range', f'{base+10}-{base+54}', '--mint', mint, '--quiet'],
            cwd=self.folder, stdin=subprocess.DEVNULL, stdout=self.open_log, stderr=self.open_log)
        try:
            def ready():
                if self.proc.poll() is not None:
                    raise RuntimeError('Local validator exited before opening RPC')
                try: return self.rpc('getGenesisHash')
                except (OSError,ValueError): return None
            self.genesis = until(ready)
            self.hot_key, self.hot = self.key('hot')
            self.nonces = []
            for n in range(nonce_count):
                key, addr = self.key('nonce'+str(n))
                self.cli('create-nonce-account',key,'.01','--nonce-authority',self.hot)
                self.nonces.append(addr)
            self.pay(self.hot,'5')
            until(lambda: self.balance(self.hot)==5*LAMPORTS)
        except BaseException:
            self.close()
            raise

    def close(self):
        self.proc.terminate()
        try: self.proc.wait(timeout=15)
        except subprocess.TimeoutExpired:
            self.proc.kill();self.proc.wait()
        self.open_log.close()

    def key(self, label):
        key = self.folder/(label+'.json')
        subprocess.run([self.bin/'solana-keygen','new','--no-bip39-passphrase','--silent','-o',key],
            check=True,stdout=subprocess.DEVNULL,timeout=12)
        key.chmod(0o600)
        pub = subprocess.check_output([self.bin/'solana-keygen','pubkey',key],text=True,timeout=10).strip()
        return key,pub

    def rpc(self, method, *params):
        req = Request(self.url,data=json.dumps(dict(jsonrpc='2.0',id=1,method=method,params=params)).encode(),
                      headers={'Content-Type':'application/json'})
        with LOCAL.open(req, timeout=7) as response:
            obj = json.load(response)
        if 'error' in obj:
            raise ValueError(str(obj['error'])[:220])
        return obj['result']

    def cli(self,*args, signer=None):
        raw=subprocess.check_output([self.bin/'solana','--url',self.url,'--config',self.folder/'isolated-cli.yml',
            '--keypair',signer or self.payer,'--commitment','confirmed','--output','json',*args],timeout=60,text=True)
        return json.loads(raw)

    def pay(self, address, amount, signer=None):
        return self.cli('transfer','--allow-unfunded-recipient',address,str(amount),signer=signer)['signature']

    def balance(self,address):
        return self.rpc('getBalance',address,{'commitment':'finalized'})['value']

    def route(self):
        return dict(SOL_RPC_URL=self.url, EXCHANGE_SOL_LAB_GENESIS=self.genesis,EXCHANGE_SOL_PAYOUT_ADDRESS=self.hot,
                    EXCHANGE_SOL_PAYOUT_NONCE_ACCOUNTS=','.join(self.nonces),EXCHANGE_SOL_PAYOUT_MAX_FEE_LAMPORTS='20000',
                    EXCHANGE_WITHDRAW_SOL_FEE='0.001')


def authorized(case,token,address,amount='0.12'):
    f=case.f
    challenge=f.api('/withdrawals/challenge',token,dict(network='SOL',asset='SOL',address=address,amount=amount,fee='0.001'),uuid.uuid4().hex)
    msg=(f.path/'mailbox'/(challenge['challenge']+'.eml')).read_text()
    assert address in msg and amount in msg
    body=dict(challenge=challenge['challenge'],code=re.search(r'验证码 (\d{8})',msg).group(1))
    key=challenge['item']['id']
    finish=lambda:f.api('/withdrawals/'+key+'/confirm',token,body)
    assert finish()['state']=='review' and finish()['state']=='review'
    return key


def signed(f,v,pkg):
    path=f.path/(pkg['intent']['withdrawal']+'-'+str(pkg['intent']['revision'])+'.json')
    path.write_text(json.dumps(pkg))
    env={**f.env,'EXCHANGE_SOL_SIGNER_GENESIS':v.genesis}
    return json.loads(subprocess.check_output([BIN,'sign-withdrawal',path,v.hot_key,f.path/'approval.pub'],env=env,text=True,timeout=10))


def main():
    with tempfile.TemporaryDirectory(prefix='exchange-sol-e2e-') as d, ExitStack() as stack:
        v=Validator(d);stack.callback(v.close)
        with Instance(sol_lab=v.route()) as f:
            c=PlatformCase();c.f=f
            assert f.api('/health')['mode']=='sol-lab'
            admin=f.api('/login',data=f.staff['平台管理员'])['token']
            (f.path/'approval.pub').write_bytes(subprocess.check_output([BIN,'withdrawal-approval-key'],env=f.env))
            users=[]
            for n in range(4):
                token,uid,_=c.user('sol-holder-'+str(n))
                _,dep=v.key('deposit'+str(n));_,dest=v.key('external'+str(n))
                f.cli('add-sol-lab-address',dep)
                assert f.cmd(token,'address',network='SOL')['address']==dep
                sig=v.pay(dep,'.5')
                users.append((token,dep,dest,sig))
            for t,dep,_,sig in users:
                until(lambda: v.rpc('getTransaction',sig,{'encoding':'json','commitment':'finalized','maxSupportedTransactionVersion':1}))
                f.verify(t,'SOL',sig)
                c.wait_for(lambda: c.wallet(t,'funding','SOL')==Decimal('.5'))
            orders=[authorized(c,t,dest) for t,_,dest,_ in users]
            def post(k,path,body,want=200):
                return f.api('/withdrawals/'+orders[k]+'/'+path,admin,body,want=want)
            def prepare(k,action='approve',prior=0,want=200):
                return post(k,'prepare',{'action':action,'revision':prior,'reason':'本地 SOL 核验'},want)
            def state(k):
                return f.api('/withdrawals/'+orders[k],users[k][0])['item']
            def settle(k,status):
                def check():
                    r=state(k)
                    return r if r['state']==status else None
                return until(check,80)
            def attach(k,s):
                return post(k,'signed',{'revision':s['revision'],'raw':s['raw']})
            with ThreadPoolExecutor(2) as pool:
                p0,p1=list(pool.map(prepare,(0,1)))
            assert {p0['intent']['nonceAccount'],p1['intent']['nonceAccount']}==set(v.nonces)
            prepare(2,want=(422,503))
            out0=signed(f,v,p0);out1=signed(f,v,prepare(1,'void',1))
            attach(0,out0);attach(0,out0);attach(1,out1)
            paid,voided=settle(0,'done'),settle(1,'refunded')
            assert paid['txHash']==out0['txHash'] and paid['finalRevision']==1 and v.balance(users[0][2])==120000000
            assert voided['txHash']==out1['txHash'] and voided['finalRevision']==2 and v.balance(users[1][2])==0
            assert c.wallet(users[1][0],'funding','SOL')==Decimal('.5')
            print('Agave finalized native payment and mutually exclusive nonce cancellation; recipient received 120,000,000 lamports.',flush=True)
            p2=prepare(2);outside=signed(f,v,p2)
            prepare(2,'void',1)
            f.stop()
            try:
                assert v.rpc('sendTransaction',outside['raw'],{'encoding':'base64'})==outside['txHash']
            finally: f.start()
            result=settle(2,'done')
            assert result['finalRevision']==1 and result['revision']==2 and result['txHash']==outside['txHash']
            assert v.balance(users[2][2])==120000000
            assert [r['id'] for r in f.api('/withdrawals/staff?reference='+outside['txHash'],admin)['items']]==[orders[2]]
            print('Restart recovered the externally broadcast payment by nonce history before any signature had been uploaded.',flush=True)
            p3=prepare(3);failure=signed(f,v,p3)
            balance=v.balance(v.hot)
            v.pay(users[0][2],format(Decimal(balance-1000000-5000)/LAMPORTS,'f'),signer=v.hot_key)
            until(lambda:v.balance(v.hot)==1000000)
            assert v.rpc('sendTransaction',failure['raw'],{'encoding':'base64','skipPreflight':True})==failure['txHash']
            denied=settle(3,'refunded')
            assert denied['finalRevision']==1 and int(denied['networkFee'])>0 and v.balance(users[3][2])==0
            assert c.wallet(users[3][0],'funding','SOL')==Decimal('.5')
            for k in range(4):
                report=json.loads(subprocess.check_output([BIN,'verify-sol-withdrawal',orders[k]],env=f.env,text=True))
                assert report['verified'] and report['paid']==(k in (0,2))
                assert c.wallet(users[k][0],'withdrawal','SOL','held')==0
            f.cli('audit-withdrawals');f.cli('audit-wallets');c.tearDown()
            print('Actual finalized runtime failure, network fees, independent replay of all four withdrawals and ledger conservation verified.',flush=True)


if __name__=='__main__':
    main()
