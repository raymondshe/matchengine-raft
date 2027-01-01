"""Two network-isolated Bitcoin Core regtest nodes. Only the offline node has private keys."""
import base64
import json
import os
import re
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
from urllib.error import HTTPError, URLError
from urllib.request import Request, ProxyHandler, build_opener

from fixture import BIN, Instance
from test_platform import PlatformCase

HTTP=build_opener(ProxyHandler({}))
S=10**8


class Core:
    def __init__(self,folder):
        self.folder=folder
        folder.mkdir(mode=0o700)
        with socket.socket() as s:
            s.bind(('127.0.0.1',0)); port=s.getsockname()[1]
        self.url='http://127.0.0.1:'+str(port)
        self.cookie=folder/'regtest/.cookie'
        self.proc=subprocess.Popen([os.environ.get('BITCOIND_BIN','bitcoind'),'-regtest','-datadir='+str(folder),
            '-rpcport='+str(port),'-listen=0','-discover=0','-dnsseed=0','-networkactive=0','-server=1',
            '-txindex=1','-fallbackfee=0.00002000','-rpcthreads=12','-rpcworkqueue=256','-printtoconsole=0'],
            stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            for _ in range(160):
                if self.proc.poll() is not None: raise RuntimeError('Bitcoin Core did not start')
                try:
                    if self.rpc('getblockchaininfo')['chain']=='regtest': break
                except (OSError, RuntimeError): pass
                time.sleep(.1)
            else: raise RuntimeError('Regtest RPC unavailable')
        except BaseException: self.close();raise
    def rpc(self,method,params=(),wallet=None):
        headers={'content-type':'application/json','authorization':'Basic '+base64.b64encode(self.cookie.read_bytes().strip()).decode()}
        req=Request(self.url+('/wallet/'+wallet if wallet else ''), headers=headers,
            data=json.dumps({'jsonrpc':'2.0','id':1,'method':method,'params':params}).encode())
        try:r=HTTP.open(req,timeout=25)
        except HTTPError as err:r=err
        with r:out=json.load(r)
        if out.get('error'):raise RuntimeError(method+' '+str(out['error']))
        return out['result']
    def close(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:self.proc.wait(timeout=12)
            except subprocess.TimeoutExpired:self.proc.kill();self.proc.wait()


class BitcoinLab:
    def __init__(self):
        self.stack=ExitStack()
        try:
            self.path=Path(self.stack.enter_context(tempfile.TemporaryDirectory(prefix='exchange-btc-')))
            self.live=Core(self.path/'watch');self.stack.callback(self.live.close)
            self.offline=Core(self.path/'offline');self.stack.callback(self.offline.close)
            self.live.rpc('createwallet',{'wallet_name':'watch','disable_private_keys':True,'blank':True})
            for w in ('custody','funding','receipts'):self.offline.rpc('createwallet',{'wallet_name':w})
            self.source=self.addr('custody');self.miner=self.addr('funding');self.dest=self.addr()
            desc=self.offline.rpc('getaddressinfo',[self.source],'custody')['desc']
            result=self.live.rpc('importdescriptors',[[{'desc':desc,'timestamp':0}]],'watch')
            assert result[0]['success'] and not self.live.rpc('getwalletinfo',wallet='watch')['private_keys_enabled']
            first=self.live.rpc('generatetoaddress',[165,self.miner])
            self.anchor=first[0]
            self.sync()
            self.env={'BTC_RPC_URL':self.live.url+'/wallet/watch','BTC_RPC_COOKIE_FILE':str(self.live.cookie),
                'EXCHANGE_BTC_REGTEST_ANCHOR':self.anchor,'EXCHANGE_BTC_PAYOUT_ADDRESS':self.source,
                'EXCHANGE_BTC_PAYOUT_MAX_FEE_SAT':'70000','EXCHANGE_BTC_PAYOUT_FEE_RATE_SAT_VB':'3',
                'EXCHANGE_WITHDRAW_BTC_FEE':'0.0001'}
        except BaseException:self.close();raise
    def close(self):self.stack.close()
    def addr(self,w='receipts',kind='bech32'):
        return self.offline.rpc('getnewaddress',['',kind],w)
    def sync(self):
        # Relay explicit blocks only. The offline signing node never connects to any peer.
        start=self.offline.rpc('getblockcount')+1
        for h in range(start,self.live.rpc('getblockcount')+1):
            bh=self.live.rpc('getblockhash',[h])
            assert self.offline.rpc('submitblock',[self.live.rpc('getblock',[bh,0])]) is None
    def mine(self,count=1):
        # A reorg can otherwise regenerate the identical, explicitly invalidated block.
        return self.live.rpc('generatetoaddress',[count,self.addr('funding')])
    def transfer(self,address,amount):
        h=self.offline.rpc('sendtoaddress',[address,str(amount)],'funding')
        raw=self.offline.rpc('gettransaction',[h],'funding')['hex']
        assert self.live.rpc('sendrawtransaction',[raw])==h
        return h
    def received(self,dest):
        r=self.live.rpc('scantxoutset',['start',['addr('+dest+')']])
        assert r['success'];return int(Decimal(str(r['total_amount']))*S)
    def sign(self,f,package,*,accept=True):
        wid=package['intent']['withdrawal'];path=f.path/(wid+'-v'+str(package['intent']['revision'])+'-qa.json')
        path.write_text(json.dumps(package))
        cp=subprocess.run([BIN,'sign-withdrawal',path,self.offline.url+'/wallet/custody',f.path/'approval.pub'],
              env={**f.env,'EXCHANGE_BTC_SIGNER_COOKIE_FILE':str(self.offline.cookie)},capture_output=True,timeout=25)
        assert (cp.returncode==0)==accept,cp.stderr.decode()[:160]
        return json.loads(cp.stdout) if accept else None


def exercise(lab, fixture_path=None):
    with Instance(btc_lab=lab.env) as f:
        case=PlatformCase();case.f=f
        admin=f.api('/login',data=f.staff['平台管理员'])['token']
        (f.path/'approval.pub').write_bytes(subprocess.check_output([BIN,'withdrawal-approval-key'],env=f.env))
        users=[]
        for label in ['pay','void','earlier','merge','dust','conflict']+['race-'+str(n) for n in range(16)]:
            who,uid,_=case.user('btc-'+label)
            dest=lab.addr();f.cli('add-btc-regtest-address',dest)
            assert f.cmd(who,'address',network='BTC')['address']==dest
            users.append((who,uid,lab.transfer(dest,'0.25')))
        for _ in range(24):lab.transfer(lab.source,'0.055')
        lab.mine(6);lab.sync()
        for who,_,h in users:
            assert f.verify(who,'BTC',h)['new'] in (0,1) and case.wallet(who,asset='BTC')==Decimal('.25')
            assert f.verify(who,'BTC',h)['new']==0
        assert f.api('/health')['mode']=='btc-regtest'
        def submit(who,amount):
            terms={'network':'BTC','asset':'BTC','fee':'0.0001','amount':amount,'address':lab.dest}
            req=f.api('/withdrawals/challenge',who,terms,uuid.uuid4().hex)
            mail=(f.path/'mailbox'/(req['challenge']+'.eml')).read_text()
            assert lab.dest in mail
            code=re.search(r'验证码 (\d{8})',mail).group(1);path='/withdrawals/'+req['item']['id']
            f.api(path+'/confirm',who,{'challenge':req['challenge'],'code':code})
            return path
        def prepare(path,revision=0,action='approve',**fields):
            return f.api(path+'/prepare',admin,{'action':action,'revision':revision,'reason':'隔离节点核对替代交易',**fields})
        def attach(path,p):
            signed=lab.sign(f,p)
            assert signed['txHash']==p['signingHash']
            for _ in range(2):assert f.api(path+'/signed',admin,signed)['txHash']==signed['txHash']
            return signed
        def get(path,who):return f.api(path,who)['item']
        def mem(h):case.wait_for(lambda:h in lab.live.rpc('getrawmempool'),22)
        def state(path,who,expected):case.wait_for(lambda:get(path,who)['state']==expected,24);return get(path,who)
        def proof(path):return json.loads(subprocess.check_output([BIN,'verify-btc-withdrawal',path.split('/')[-1]],env=f.env))
        start=lab.received(lab.dest)
        who=users[0][0];path=submit(who,'0.01234567');p=prepare(path)
        signed=attach(path,p);mem(signed['txHash'])
        assert p['intent']['minerFeeSat']>0 and len(p['intent']['inputs'])==1
        assert len(lab.live.rpc('getrawtransaction',[signed['txHash'],True])['vout'])==2
        bumped=prepare(path,1,'bump')
        assert bumped['intent']['inputs']==p['intent']['inputs'] and bumped['intent']['minerFeeSat']>p['intent']['minerFeeSat']
        seal=attach(path,bumped);mem(seal['txHash']);assert signed['txHash'] not in lab.live.rpc('getrawmempool')
        first=lab.mine(2)[0];case.wait_for(lambda:get(path,who)['confirmations']==2,15)
        assert case.wallet(who,'withdrawal','BTC','held')==Decimal('.01244567')
        lab.live.rpc('invalidateblock',[first]);case.wait_for(lambda:get(path,who)['confirmations']==0,15)
        f.stop()
        watch_rpc=f.env['BTC_RPC_URL']
        f.env['BTC_RPC_URL']='http://127.0.0.1:9/wallet/watch'
        f.start()
        assert get(path,who)['state']=='broadcast' and case.wallet(who,'withdrawal','BTC','held')==Decimal('.01244567')
        final_blocks=lab.mine(6);time.sleep(2.3)
        assert not get(path,who)['finalRevision'] and case.wallet(who,'withdrawal','BTC','held')==Decimal('.01244567')
        f.stop();f.env['BTC_RPC_URL']=watch_rpc;f.start();done=state(path,who,'done')
        assert done['finalRevision']==2 and done['networkFee']==str(bumped['intent']['minerFeeSat'])
        assert lab.received(lab.dest)-start==1234567 and case.wallet(who,asset='BTC')==Decimal('.23755433')
        assert proof(path)['action']=='pay'
        if fixture_path:
            result=proof(path)
            fixture_path.write_text(json.dumps({'intent':bumped['intent'],'psbt':bumped['psbt'],'raw':seal['raw'],'txid':seal['txHash'],
                'block':result['block'],'position':result['index'],'merkle':lab.live.rpc('gettxoutproof',[[seal['txHash']],result['block']])},indent=2)+'\n')
        print('P2WPKH signature, RBF, two-confirmation rollback, restart and final 1,234,567 sat recipient credit verified',flush=True)
        # A deep reorg quarantines settled BTC until the same spend is confirmed again.
        lab.live.rpc('invalidateblock',[final_blocks[0]])
        case.wait_for(lambda:get(path,who)['chainHold'],20)
        assert case.me(who)['user']['frozen']
        assert 'BTC' in case.me(who)['networkHolds'] and case.me(who)['depositRestrictions'][0]['network']=='BTC'
        assert f.api('/withdrawals/reconciliation',admin)['summary']['mismatches']>0
        lab.live.rpc('reconsiderblock',[final_blocks[0]])
        case.wait_for(lambda:not get(path,who)['chainHold'] and not case.me(who)['user']['frozen'],20)
        assert proof(path)['txid']==seal['txHash'] and lab.received(lab.dest)-start==1234567
        # A different approved fee version wins on the new branch. Preserve both proofs, and settle money only once.
        lab.live.rpc('invalidateblock',[final_blocks[0]])
        case.wait_for(lambda:get(path,who)['chainHold'],20)
        lab.live.rpc('generateblock',[lab.miner,[signed['raw']]]);lab.mine(5)
        case.wait_for(lambda:not get(path,who)['chainHold'],20)
        assert get(path,who)['finalRevision']==1 and proof(path)['txid']==signed['txHash']
        assert case.wallet(who,asset='BTC')==Decimal('.23755433') and lab.received(lab.dest)-start==1234567
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT COUNT(*) FROM btc_payout_proofs WHERE wid=?',(path.split('/')[-1],)).fetchone()==(2,)
        who=users[1][0];cancel=submit(who,'0.01');pay=prepare(cancel);old=attach(cancel,pay);mem(old['txHash'])
        void=prepare(cancel,1,'void');v=attach(cancel,void);mem(v['txHash'])
        f.cmd(admin,'user_control',target=users[1][1],field='frozen',value=True,reason='隔离账本复核')
        void=prepare(cancel,2,'bump');assert void['intent']['action']=='void'
        v=attach(cancel,void);mem(v['txHash']);lab.mine(6)
        assert state(cancel,who,'refunded')['txHash']==v['txHash'] and proof(cancel)['action']=='void'
        assert case.wallet(who,asset='BTC')==Decimal('.25') and lab.received(lab.dest)-start==1234567
        who=users[2][0];old_wins=submit(who,'0.007');pay=prepare(old_wins);signed=lab.sign(f,pay)
        prepare(old_wins,1,'void')
        assert lab.live.rpc('sendrawtransaction',[signed['raw']])==signed['txHash']
        lab.mine(6);assert state(old_wins,who,'done')['finalRevision']==1
        assert proof(old_wins)['action']=='pay' and lab.received(lab.dest)-start==1934567
        merge=submit(users[3][0],'0.1');multi=prepare(merge)
        assert len(multi['intent']['inputs'])>=2
        mem(attach(merge,multi)['txHash']);lab.mine(6);state(merge,users[3][0],'done')
        # Exact residual is below the change dust floor. Bumping may add a mature confirmed input.
        dust=submit(users[4][0],'0.0549958');small=prepare(dust)
        assert len(small['intent']['inputs'])==1 and small['intent']['minerFeeSat']==420
        original=attach(dust,small);mem(original['txHash'])
        assert len(lab.live.rpc('getrawtransaction',[original['txHash'],True])['vout'])==1
        more=prepare(dust,1,'bump',feeRateSatVb=10)
        assert len(more['intent']['inputs'])==2 and more['intent']['inputs'][0]==small['intent']['inputs'][0]
        mem(attach(dust,more)['txHash']);lab.mine(6);state(dust,users[4][0],'done')
        paths=[submit(u[0],'0.02') for u in users[6:]]
        begin=time.monotonic()
        with ThreadPoolExecutor(len(paths)) as pool:packages=list(pool.map(prepare,paths))
        elapsed=time.monotonic()-begin
        coins=[(c['txid'],c['vout']) for pkg in packages for c in pkg['intent']['inputs']]
        assert len(coins)==len(set(coins))
        with ThreadPoolExecutor(8) as pool:published=list(pool.map(attach,paths,packages))
        for pay in published:mem(pay['txHash'])
        lab.mine(6)
        for path,(u,_,_) in zip(paths,users[6:]):state(path,u,'done')
        assert lab.received(lab.dest)-start==1934567+10000000+5499580+len(paths)*2000000
        assert f.api('/withdrawals/reconciliation',admin)['summary']['mismatches']==0
        f.cli('audit-wallets')
        case.tearDown()
        print(f'{len(paths)} concurrent approvals in {elapsed:.3f}s, distinct spent UTXOs and exact recipient balance verified',flush=True)
        print('Deep reorg alternative payment, frozen cancellation fee bump, multi-input and dust-change replacement reconciled',flush=True)
        who=users[5][0];conflict=submit(who,'0.008');pay=prepare(conflict);old=lab.sign(f,pay)
        void=prepare(conflict,1,'void');cancelled=attach(conflict,void);mem(cancelled['txHash'])
        block=lab.mine(6)[0];state(conflict,who,'refunded')
        lab.live.rpc('invalidateblock',[block]);case.wait_for(lambda:get(conflict,who)['chainHold'],20)
        lab.live.rpc('generateblock',[lab.miner,[old['raw']]]);lab.mine(5)
        case.wait_for(lambda:any('须人工核账' in a.get('nodeNote','') for a in f.api(conflict,admin)['attempts']),20)
        assert case.me(who)['user']['frozen'] and case.wallet(who,asset='BTC')==Decimal('.25')
        assert f.api('/withdrawals/reconciliation',admin)['summary']['mismatches']>0
        print('Opposite outcome after deep reorganization retained signed evidence and kept funds quarantined',flush=True)


if __name__=='__main__':
    import argparse
    parser=argparse.ArgumentParser();parser.add_argument('--export-fixture',type=Path)
    args=parser.parse_args()
    lab=BitcoinLab()
    try:exercise(lab,args.export_fixture)
    finally:lab.close()
