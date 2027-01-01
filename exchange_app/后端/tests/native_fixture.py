"""Read-only mainnet-shaped Bitcoin Core, BSC and Solana RPC fixtures; all funds live in a temporary database."""
import hashlib
import json
import struct
import threading
import time
import uuid
from collections import Counter
from decimal import Decimal
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer

ALPHABET='123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz'
BTC_GENESIS='000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f'
SOL_GENESIS='5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d'
SYSTEM='1'*32
def sha(s): return hashlib.sha256(s).digest()
def b58(b):
    n=int.from_bytes(b,'big');v=''
    while n:n,i=divmod(n,58);v=ALPHABET[i]+v
    return '1'*(len(b)-len(b.lstrip(b'\0')))+v
def bitcoin_address(seed):
    pk=sha(seed.encode())[:20];data=b'\0'+pk
    return b58(data+sha(sha(data))[:4]),'76a914'+pk.hex()+'88ac'
def addr(n,label):
    if n=='BTC':return bitcoin_address(label)[0]
    raw=sha(label.encode())
    return '0x'+raw[:20].hex() if n=='BSC' else b58(raw)
def sat(q):return int(Decimal(str(q))*10**8)
class Handler(BaseHTTPRequestHandler):
    def log_message(self,*_):pass
    def do_POST(self):
        request=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        n=self.path.strip('/');f=self.server.fixture
        try:
            gate=f.gate
            if gate and (n,request['method'])==gate[:2]:
                gate[2].set();gate[3].wait(8)
            with f.lock:
                m=request['method'];f.calls[n,m]+=1
                if n=='BTC' and f.auth and self.headers.get('Authorization')!=f.auth:raise ValueError('credentials')
                result=f.response(n,m,request['params'])
            data={'jsonrpc':'2.0','id':request['id'],'result':result}
        except (KeyError,ValueError,IndexError) as e:
            data={'jsonrpc':'2.0','id':request['id'],'error':{'code':-1,'message':'fixture response unavailable'}}
        body=json.dumps(data).encode();self.send_response(200);self.send_header('Content-Type','application/json');self.send_header('Content-Length',str(len(body)));self.end_headers()
        try:self.wfile.write(body)
        except (BrokenPipeError,ConnectionResetError):pass

class NativeFixture:
    def __init__(self,f):
        self.f=f;self.heights={'BTC':100,'BSC':100,'SOL':100};self.final_bsc=100;self.wrong=set();self.auth=None
        self.records={n:{} for n in self.heights};self.forks={};self.scripts={};self.calls=Counter();self.lock=threading.RLock()
        self.gate=None;self.anchor=int(time.time());self.offline=set()
        self.node=ThreadingHTTPServer(('127.0.0.1',0),Handler);self.node.fixture=self
        threading.Thread(target=self.node.serve_forever,daemon=True).start()
        f.stop()
        url='http://127.0.0.1:'+str(self.node.server_port)
        f.env.update(BTC_RPC_URL=url+'/BTC',BSC_RPC_URL=url+'/BSC',SOL_RPC_URL=url+'/SOL')
        f.start()
    def close(self):
        self.node.shutdown();self.node.server_close()
    def address(self,n,label):
        if n=='BTC':
            a,s=bitcoin_address(label);self.scripts[a]=s;return a
        return addr(n,label)
    def assign(self,case,t,n,label):
        a=self.address(n,label);case.f.cli('add-address',n,a)
        assert case.f.cmd(t,'address',network=n)['address']==a;return a
    def block_hash(self,n,h):
        if n=='BTC' and h==0:return BTC_GENESIS
        version=self.forks.get((n,h),'')
        b=sha(f'{n}/{h}/{version}'.encode())
        return b.hex() if n=='BTC' else ('0x'+b.hex() if n=='BSC' else b58(b))
    def create(self,n,to,raw,*,source=None,auto=True,valid=True,coinbase=False,extra=None,inner=False,prev=None):
        with self.lock:
            self.heights[n]+=1;h=self.heights[n];hb=self.block_hash(n,h);ts=int(time.time())
            if n=='BTC':
                source=source or self.address(n,'external-btc')
                inputs=bytes(32) if coinbase else bytes.fromhex(prev)[::-1] if prev else sha(uuid.uuid4().bytes)
                vout=0xffffffff if coinbase else 0
                vin=inputs+struct.pack('<I',vout)+b'\x02\x01\x01'+b'\xff'*4
                outputs=[(to,raw)]+(extra or [])
                wires=[];outs=[]
                for i,(a,q) in enumerate(outputs):
                    script=bytes.fromhex(self.scripts[a]);wires.append(struct.pack('<Q',q)+bytes([len(script)])+script)
                    outs.append({'n':i,'scriptPubKey':{'address':a,'hex':script.hex()},'value':q/10**8})
                wire=struct.pack('<I',2)+b'\x01'+vin+bytes([len(outs)])+b''.join(wires)+struct.pack('<I',h)
                tx=sha(sha(wire))[::-1].hex()
                row={'txid':tx,'hex':wire.hex(),'in_active_chain':True,'blockhash':hb,'vin':[{'txid':inputs[::-1].hex(),'vout':vout,'prevout':{'scriptPubKey':{'hex':self.scripts[source]}}}], 'vout':outs}
                data={'row':row,'to':[x[0] for x in outputs]}
            elif n=='BSC':
                tx='0x'+sha(uuid.uuid4().bytes).hex();source=source or addr(n,'external-bsc');self.final_bsc=h
                row={'hash':tx,'to':to,'from':source,'value':hex(raw),'blockHash':hb,'blockNumber':hex(h)}
                rc={'transactionHash':tx,'to':to,'from':source,'status':hex(int(valid)),'blockHash':hb,'blockNumber':hex(h)}
                data={'row':row,'receipt':rc,'to':[to]}
            else:
                tx=b58(sha(uuid.uuid4().bytes)+sha(uuid.uuid4().bytes));source=source or addr(n,'external-sol')
                ix={'programId':SYSTEM,'parsed':{'type':'transfer','info':{'source':source,'destination':to,'lamports':raw}}}
                keys=[{'pubkey':source},{'pubkey':to}];inner_ix=[{'index':0,'instructions':[ix]}] if inner else []
                instructions=[{'programId':addr(n,'outer-program')}] if inner else [ix]
                meta={'err':None if valid else {'err':'reverted'},'preBalances':[raw+5000,200],'postBalances':[0,200+raw],'innerInstructions':inner_ix}
                row={'slot':h,'version':1,'blockTime':ts,'meta':meta,'transaction':{'signatures':[tx],'message':{'accountKeys':keys,'instructions':instructions}}}
                data={'row':row,'to':[to]}
            self.records[n][tx]={**data,'height':h,'time':ts,'hash':hb,'auto':auto};return tx
    def response(self,n,m,args):
        if n in self.offline:raise ValueError('offline')
        h=self.heights[n];db=self.records[n]
        if n=='BTC':
            if m=='getblockcount':return h
            if m=='getblockhash':return ('f'*64 if n in self.wrong and args[0]==0 else self.block_hash(n,args[0]))
            if m=='getrawtransaction':
                r=db[args[0]];return r['row']['hex'] if args[1]==0 else r['row']
            if m in ('getblock','getblockheader'):
                height=next(i for i in range(h,-1,-1) if self.block_hash(n,i)==args[0] or any(r['hash']==args[0] and r['height']==i for r in db.values()))
                canonical=self.block_hash(n,height);b={'hash':args[0],'height':height,'time':self.anchor,'confirmations':h-height+1 if args[0]==canonical else -1,'previousblockhash':self.block_hash(n,height-1)}
                if m=='getblock':b['tx']=[r['row'] for r in db.values() if r['hash']==canonical and r['height']==height and r['auto']]
                return b
        if n=='BSC':
            if m=='eth_chainId':return '0x1' if n in self.wrong else '0x38'
            if m=='eth_getBlockByNumber':
                tag,full=args;v=self.final_bsc if tag=='finalized' else h if tag=='latest' else int(tag,16)
                return {'hash':self.block_hash(n,v),'number':hex(v),'parentHash':self.block_hash(n,v-1),'timestamp':hex(self.anchor),'transactions':[r['row'] for r in db.values() if full and r['auto'] and r['height']==v]}
            if m=='eth_getTransactionReceipt':return db.get(args[0],{}).get('receipt')
            if m=='eth_getTransactionByHash':return db.get(args[0],{}).get('row')
        if n=='SOL':
            if m=='getGenesisHash':return 'other-cluster' if n in self.wrong else SOL_GENESIS
            if m=='getSlot':return h
            if m=='getBlock':
                if args[1].get('maxSupportedTransactionVersion',-1)<1:raise ValueError('version 1')
                return {'blockhash':self.block_hash(n,args[0]),'blockTime':self.anchor}
            if m=='getTransaction':
                if args[1].get('maxSupportedTransactionVersion',-1)<1:raise ValueError('version 1')
                return db.get(args[0],{}).get('row')
            if m=='getSignaturesForAddress':
                a,opt=args;rows=[{'signature':tx,'slot':r['height'],'err':r['row']['meta']['err'],'confirmationStatus':'finalized'} for tx,r in reversed(list(db.items())) if a in r['to'] and r['auto']]
                if opt.get('before'):rows=rows[next(i for i,r in enumerate(rows) if r['signature']==opt['before'])+1:]
                if opt.get('until'):
                    end=next((i for i,r in enumerate(rows) if r['signature']==opt['until']),len(rows));rows=rows[:end]
                return rows[:opt['limit']]
        raise ValueError('unknown method')
