"""Local JSON-RPC peer and independently signed EIP-155 vectors for withdrawal regression."""
import json,threading,time
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
from pathlib import Path
from urllib.request import Request,build_opener,ProxyHandler

VECTORS=json.loads((Path(__file__).parent/'fixtures/withdrawal-transactions.json').read_text())
SOURCE,DEST=VECTORS['source'],VECTORS['address']
TOKEN='0xdac17f958d2ee523a2206206994597c13d831ec7'
TRANSFER='0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef'
opener=build_opener(ProxyHandler({}))
def rpc(url,method,params,*,timeout=8):
    q=Request(url,data=json.dumps({'jsonrpc':'2.0','id':1,'method':method,'params':params}).encode(),headers={'Content-Type':'application/json'})
    with opener.open(q,timeout=timeout) as reply:return json.load(reply)
class PayoutRPC:
    def __init__(self,f,native=None):
        self.original={'ERC20':f.env['ETH_RPC_URL'],'BSC':f.env.get('BSC_RPC_URL','')}
        self.sent=[];self.receipts={};self.blocks={};self.final=9999;self.height=10000;self.bad_chain=None
        self.estimate_gate=None;self.silence_send=False;self.nonce=7;self.price=2_000_000_000
        self.hashes={row['raw']:row['hash'] for asset in VECTORS['asset'].values() for row in asset.values()}
        self.lock=threading.RLock();peer=self
        class Handler(BaseHTTPRequestHandler):
            def log_message(self,*args):pass
            def do_POST(self):
                msg=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                try:reply=peer.answer(self.path[1:],msg['method'],msg['params'])
                except Exception:reply={'jsonrpc':'2.0','id':1,'error':{'code':-32000,'message':'peer unavailable'}}
                data=json.dumps(reply).encode();self.send_response(200);self.send_header('Content-Type','application/json');self.send_header('Content-Length',str(len(data)));self.end_headers();self.wfile.write(data)
        self.server=ThreadingHTTPServer(('127.0.0.1',0),Handler);threading.Thread(target=self.server.serve_forever,daemon=True).start()
        f.stop();u='http://127.0.0.1:'+str(self.server.server_port)
        f.env.update(ETH_RPC_URL=u+'/ERC20',BSC_RPC_URL=u+'/BSC',EXCHANGE_ETH_PAYOUT_ADDRESS=SOURCE,EXCHANGE_BSC_PAYOUT_ADDRESS=SOURCE,
            EXCHANGE_ETH_PAYOUT_MAX_GAS_PRICE_WEI='80000000000',EXCHANGE_BSC_PAYOUT_MAX_GAS_PRICE_WEI='80000000000',
            EXCHANGE_WITHDRAW_USDT_ERC20_FEE='0.5',EXCHANGE_WITHDRAW_ETH_FEE='0.001',EXCHANGE_WITHDRAW_BNB_FEE='0.0005')
        f.start()
    def answer(self,n,m,p):
        if m=='eth_estimateGas' and self.estimate_gate is not None:self.estimate_gate[0].set();self.estimate_gate[1].wait(8)
        if m=='eth_chainId' and self.bad_chain:r=self.bad_chain
        elif m=='eth_getTransactionCount':r=hex(self.nonce)
        elif m=='eth_gasPrice':r=hex(self.price)
        elif m=='eth_estimateGas':r=hex(65000 if p[0]['to']==TOKEN else 21000)
        elif m=='eth_sendRawTransaction':
            with self.lock:self.sent.append(p[0])
            if self.silence_send:raise RuntimeError()
            r=self.hashes[p[0]]
        elif m=='eth_getTransactionReceipt' and p[0] in self.hashes.values():r=self.receipts.get(p[0])
        elif m=='eth_getBlockByNumber' and p[0]=='finalized' and (n=='ERC20' or self.receipts):
            r=self.blocks.get(self.final,{'number':hex(self.final),'hash':'0x'+format(self.final,'064x'),'transactions':[],'timestamp':hex(int(time.time()))})
        elif m=='eth_getBlockByNumber' and p[0].startswith('0x') and int(p[0],16) in self.blocks:r=self.blocks[int(p[0],16)]
        elif not self.original.get(n) and m=='eth_chainId':r='0x38'
        else:return rpc(self.original[n],m,p)
        return {'jsonrpc':'2.0','id':1,'result':r}
    def mine(self,asset,kind='pay',*,success=True,token_qty=12345678,final=True):
        tx=VECTORS['asset'][asset][kind]['hash']
        self.height+=1;h=self.height;block='0x'+format(h,'064x');is_token=asset=='USDT' and kind!='void'
        to=TOKEN if is_token else SOURCE if kind=='void' else DEST
        log={'address':TOKEN,'topics':[TRANSFER,'0x'+SOURCE[2:].rjust(64,'0'),'0x'+DEST[2:].rjust(64,'0')],'data':'0x'+format(token_qty,'064x')}
        self.blocks[h]={'number':hex(h),'hash':block,'timestamp':hex(int(time.time())),'transactions':[tx]}
        self.receipts[tx]={'transactionHash':tx,'from':SOURCE,'to':to,'blockNumber':hex(h),'blockHash':block,'transactionIndex':'0x0','gasUsed':'0x5208','effectiveGasPrice':hex(2_000_000_000 if kind=='pay' else 2_250_000_000),'status':hex(int(success)),'logs':[log] if is_token else []}
        if final:self.final=h
        return tx
    def close(self):self.server.shutdown();self.server.server_close()
