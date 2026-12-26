"""Optional end-to-end exercise on two private Anvil chains with actual EVM execution.
Run with ANVIL_BIN pointing to Anvil and EXCHANGE_TEST_SERVER to the Rust binary.
The fixture starts fresh loopback nodes; it never accepts a remote RPC endpoint.
"""
import json,os,re,sqlite3,socket,socketserver,subprocess,threading,time,uuid
from contextlib import ExitStack,closing
from decimal import Decimal
from pathlib import Path
from fixture import Instance
from payout_fixture import TOKEN,rpc
from test_platform import PlatformCase

def free_port():
    with socket.socket() as s:s.bind(('127.0.0.1',0));return s.getsockname()[1]
class LocalChain:
    def __init__(self,chain_id, *, accounts=10):
        p=free_port();self.url='http://127.0.0.1:'+str(p)
        self.proc=subprocess.Popen([os.environ.get('ANVIL_BIN','anvil'),'--silent','--host','127.0.0.1','--chain-id',str(chain_id),'--accounts',str(accounts),'--port',str(p)],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            for _ in range(100):
                try:
                    self.accounts=self.call('eth_accounts');break
                except OSError:time.sleep(.05)
            assert len(self.accounts)>=6 and int(self.call('eth_chainId'),16)==chain_id
        except BaseException:self.close();raise
        self.source,self.payer=self.accounts[:2];self.dest=self.accounts[4]
    def call(self,m,*p):
        r=rpc(self.url,m,list(p),timeout=60 if m=='anvil_mine' else 8)
        if 'error' in r:raise RuntimeError(str(r['error']))
        return r['result']
    def close(self):self.proc.terminate();self.proc.wait(timeout=5)
    def send(self,to,*,value=None,data=None):
        tx={'from':self.payer,'to':to}
        if value is not None:tx['value']=hex(value)
        if data:tx['data']=data
        return self.call('eth_sendTransaction',tx)
    def install_token(self):
        code=json.loads((Path(__file__).parent/'fixtures/withdrawal-local-token.json').read_text())['runtime']
        self.call('anvil_setCode',TOKEN,code)
        for address in (self.payer,self.source):self.send(TOKEN,data='0x40c10f19'+address[2:].rjust(64,'0')+format(2_000_000_000,'064x'))
    def token_balance(self,address):
        return int(self.call('eth_call',{'to':TOKEN,'data':'0x70a08231'+address[2:].rjust(64,'0')},'latest'),16)
    def send_asset(self,asset,dest,amount):
        if asset=='USDT':return self.send(TOKEN,data='0xa9059cbb'+dest[2:].rjust(64,'0')+format(int(Decimal(str(amount))*10**6),'064x'))
        return self.send(dest,value=int(Decimal(str(amount))*10**18))
    def finalize(self):self.call('anvil_mine',hex(70),'0x0')
    def received(self,asset):return self.token_balance(self.dest) if asset=='USDT' else int(self.call('eth_getBalance',self.dest,'latest'),16)
class LocalSigner:
    """Exercise the Clef wire protocol using the isolated node's funded, unlocked test account."""
    def __init__(self,f,chains):
        self.path=str(f.path/'signer.ipc');self.calls=0;fixture=self
        class Handler(socketserver.StreamRequestHandler):
            def handle(self):
                q=json.loads(self.rfile.readline());assert q['method']=='account_signTransaction'
                tx=q['params'][0];node=chains[int(tx['chainId'],16)];assert tx['from']==node.source.lower()
                raw=node.call('eth_signTransaction',tx)
                if isinstance(raw,dict):raw=raw['raw']
                fixture.calls+=1;reply={'jsonrpc':'2.0','id':1,'result':{'raw':raw}}
                self.wfile.write(json.dumps(reply).encode()+b'\n')
        self.server=socketserver.ThreadingUnixStreamServer(self.path,Handler);threading.Thread(target=self.server.serve_forever,daemon=True).start()
    def close(self):self.server.shutdown();self.server.server_close()
class PayoutLab:
    def __init__(self,f):
        self.f=f;self.stack=ExitStack()
        try:
            self.eth=LocalChain(1);self.stack.callback(self.eth.close)
            self.bsc=LocalChain(56);self.stack.callback(self.bsc.close)
            self.eth.install_token()
            self.signer=LocalSigner(f,{1:self.eth,56:self.bsc});self.stack.callback(self.signer.close)
            f.stop();f.env.update(ETH_RPC_URL=self.eth.url,BSC_RPC_URL=self.bsc.url,
                EXCHANGE_ETH_PAYOUT_ADDRESS=self.eth.source,EXCHANGE_BSC_PAYOUT_ADDRESS=self.bsc.source,
                EXCHANGE_ETH_PAYOUT_MAX_GAS_PRICE_WEI='100000000000',EXCHANGE_BSC_PAYOUT_MAX_GAS_PRICE_WEI='100000000000',
                EXCHANGE_WITHDRAW_USDT_ERC20_FEE='0.5',EXCHANGE_WITHDRAW_ETH_FEE='0.001',EXCHANGE_WITHDRAW_BNB_FEE='0.0005')
            f.start()
            self.bin=os.environ['EXCHANGE_TEST_SERVER'];self.pin=f.path/'approval.pub'
            self.pin.write_bytes(subprocess.check_output([self.bin,'withdrawal-approval-key'],env=f.env,stderr=subprocess.DEVNULL))
        except BaseException:self.close();raise
    def close(self):self.stack.close()
    def sign(self,pkg,http=False):
        target=self.f.path/(pkg['intent']['withdrawal']+'.json');target.write_text(json.dumps(pkg))
        no_db=self.f.path/'signer-has-no-database.sqlite3'
        cp=subprocess.run([self.bin,'sign-withdrawal',str(target),(self.bsc.url if pkg['intent']['network']=='BSC' else self.eth.url) if http else self.signer.path,str(self.pin)],env={**self.f.env,'EXCHANGE_DB':str(no_db)},capture_output=True,text=True,timeout=12)
        assert cp.returncode==0,cp.stderr;assert not no_db.exists()
        return json.loads(cp.stdout)
    def mine_payout(self,asset,h):
        node=self.bsc if asset=='BNB' else self.eth
        end=time.monotonic()+18
        while time.monotonic()<end:
            if node.call('eth_getTransactionReceipt',h):break
            time.sleep(.15)
        else:raise AssertionError('signed transaction did not reach the local EVM')
        node.finalize()
def main():
    from mail_code_fixture import set_marker,has_marker,letter
    with Instance() as f:
        lab=PayoutLab(f);case=PlatformCase();case.f=f
        try:
            admin=f.api('/login',data=f.staff['平台管理员'])['token']
            for asset,fee,amt in [('USDT','0.5','12.345678'),('ETH','0.001','0.125'),('BNB','0.0005','0.125')]:
                n='BSC' if asset=='BNB' else 'ERC20';node=lab.bsc if asset=='BNB' else lab.eth
                who,uid,_=case.user('evm-'+asset);dest='0x'+uuid.uuid4().hex+'a5'*4
                f.cli('add-address',n,dest);assert f.cmd(who,'address',network=n)['address']==dest
                h=node.send_asset(asset,dest,80 if asset=='USDT' else 1);node.finalize();assert f.verify(who,n,h)['new'] in (0,1)
                assert case.wallet(who,asset=asset)==(80 if asset=='USDT' else 1)
                marker='Ec_'+asset+'7'
                set_marker(f,who,marker)
                before=node.received(asset);q=f.api('/withdrawals/challenge',who,{'network':n,'asset':asset,'amount':amt,'fee':fee,'address':node.dest},uuid.uuid4().hex)
                message=letter(f,q['challenge'])
                has_marker(message,marker)
                assert all(v in message.get_content() for v in ('网络 '+n,'收款地址 '+node.dest.lower(),'到账 '+amt+' '+asset,'手续费 '+fee+' '+asset))
                code=re.search(r'验证码 (\d{8})',(f.path/'mailbox'/(q['challenge']+'.eml')).read_text()).group(1)
                base='/withdrawals/'+q['item']['id'];f.api(base+'/confirm',who,{'challenge':q['challenge'],'code':code})
                pkg=f.api(base+'/prepare',admin,{'action':'approve','revision':0});signed=lab.sign(pkg,http=asset!='ETH')
                out=f.api(base+'/signed',admin,signed);assert out['txHash']==signed['txHash']
                lab.mine_payout(asset,signed['txHash']);case.wait_for(lambda:f.api(base,who)['item']['state']=='done',15)
                delta=node.received(asset)-before;assert delta==int(Decimal(amt)*(10**(6 if asset=='USDT' else 18)))
                audit=f.api('/withdrawals/reconciliation',admin)['summary'];assert audit['mismatches']==0;f.cli('audit-wallets');case.tearDown()
                print(asset,'actual EVM recipient delta',delta,'base units; local finalized receipt, ledger and offline signature verified',flush=True)
            assert lab.signer.calls==1
        finally:f.stop();lab.close()
if __name__=='__main__':main()
