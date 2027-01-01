"""Local RPC fixtures and a temporary instance of the normal Rust server."""
import hashlib
import json
import os
import re
import socket
import subprocess
import tempfile
import threading
import time
import uuid
from decimal import Decimal
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from itertools import count
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlparse
from urllib.request import Request, urlopen
from signed_device import SignedClient

BACKEND = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get('EXCHANGE_TEST_SERVER', BACKEND / 'target/debug/exchange-server'))
ETH_TOKEN = 'dac17f958d2ee523a2206206994597c13d831ec7'
TRON_TOKEN = 'a614f803b6fd780986a42c78ec9c7f77e6ded13c'
TRANSFER = 'ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef'


def perp_samples(db, samples):
    """Replay documented mark/index pairs in a disposable historical fixture."""
    rows = list(samples)
    db.executemany("INSERT OR IGNORE INTO perp_reference_quotes(symbol,observed_ms,mark_price,index_price,received_ms) VALUES(?,?,?,?,?)",
                   [(symbol,at,mark,index,at) for symbol,at,mark,index in rows])
    db.executemany("INSERT OR IGNORE INTO mark_samples(symbol,observed_ms,price) VALUES(?,?,?)",
                   [(symbol,at,mark) for symbol,at,mark,_ in rows])


def perp_sample(db,symbol,at,price,index=None):
    perp_samples(db,[(symbol,at,price,price if index is None else index)])


def tron_address(raw):
    body = bytes.fromhex('41' + raw)
    data = body + hashlib.sha256(hashlib.sha256(body).digest()).digest()[:4]
    alphabet = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz'
    n, result = int.from_bytes(data, 'big'), ''
    while n:
        n, digit = divmod(n, 58)
        result = alphabet[digit] + result
    return result


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, data):
        self.send_bytes(json.dumps(data).encode(), content_type='application/json')

    def send_bytes(self, body, status=200, content_type='application/octet-stream'):
        self.send_response(status)
        self.send_header('Content-Type', content_type)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        f = self.server.fixture
        url = urlparse(self.path)
        if url.path=='/api/v3/simple/price':
            assert parse_qs(url.query)=={'ids':['tether'],'vs_currencies':['cny'],'include_last_updated_at':['true'],'precision':['8']}
            if not self.headers.get('User-Agent'):
                return self.send_bytes(b'{"error":"descriptive user agent required"}', 403, 'application/json')
            payload=f.c2c_reference() if callable(f.c2c_reference) else f.c2c_reference
            self.send_bytes(json.dumps(payload).encode(), f.c2c_reference_status, 'application/json')
        elif url.path=='/api/v3/aggTrades':
            q=parse_qs(url.query);sym=q['symbol'][0];n=int(q['limit'][0]);after=q.get('fromId')
            f.alert_calls.append(('trades',sym,after))
            rows=f.alert_trades.get(sym,[])
            self.reply([r for r in rows if r['a']>=int(after[0])][:n] if after else rows[-n:])
        elif url.path=='/api/v3/ticker/24hr' and 'symbol' in parse_qs(url.query):
            sym=parse_qs(url.query)['symbol'][0];f.alert_calls.append(('day',sym,None));self.reply(f.alert_tickers.get(sym,{}))
        elif url.path=='/fapi/v1/premiumIndex' and 'symbol' not in parse_qs(url.query):
            f.perp_mark_requests += 1
            if f.perp_reference_reply is not None:
                status,rows=f.perp_reference_reply()
                self.send_bytes(json.dumps(rows).encode(),status,'application/json')
            else:
                now=int(time.time()*1000)
                self.reply([{'symbol':s+'USDT','markPrice':str(f.perp_prices.get(s,p)),
                            'indexPrice':str(f.index_prices.get(s,p)),'time':f.perp_times.get(s,f.mark_times.get(s,now))}
                           for s,p in f.prices.items()])
        elif url.path=='/fapi/v1/premiumIndex':
            sym=parse_qs(url.query)['symbol'][0];f.alert_calls.append(('mark',sym,None));self.reply(f.alert_premiums.get(sym,{}))
        elif url.path.endswith('/api/v3/ticker/24hr') and getattr(f, 'market_ticker_reply', None) and parse_qs(url.query).get('symbols') != [json.dumps([s+'USDT' for s in f.prices],separators=(',',':'))]:
            symbols = parse_qs(url.query).get('symbols')
            status, rows = f.market_ticker_reply(json.loads(symbols[0]) if symbols else None)
            self.send_bytes(json.dumps(rows).encode(), status, 'application/json')
        elif url.path.endswith('/api/v3/ticker/24hr'):
            f.mark_requests += 1
            if f.spot_reference_reply is not None:
                status,rows=f.spot_reference_reply()
                self.send_bytes(json.dumps(rows).encode(),status,'application/json')
            else:
                self.reply([{'symbol': s+'USDT', 'lastPrice': str(p), 'closeTime': f.mark_times.get(s, int(time.time()*1000))}
                            for s, p in f.prices.items()])
        elif url.path in ('/api/v3/depth','/fapi/v1/depth'):
            params = parse_qs(url.query)
            symbol = params['symbol'][0]
            f.depth_requests.append((url.path,symbol,params.get('limit')))
            status, body = f.depth_books.get((url.path,symbol),(200,{'lastUpdateId':1,'bids':[],'asks':[]}))
            self.send_bytes(json.dumps(body).encode(),status,'application/json')
        elif url.path.endswith(('/api/v3/klines','/fapi/v1/markPriceKlines')):
            params = parse_qs(url.query)
            f.chart_requests.append((url.path,params))
            series=params['symbol'][0]
            if series in f.chart_overrides:
                status, body = f.chart_overrides[series]
                time.sleep(.12)
                self.send_bytes(json.dumps(body).encode(),status,'application/json')
                return
            rows = [[t,'100','103','99','102','4',t+59999] for t in (1706745600000,1706745660000,1706745720000)]
            rows = [r for r in rows if int(params.get('startTime',[0])[0]) <= r[0] <= int(params.get('endTime',[4102444800000])[0])]
            limit = int(params['limit'][0])
            self.reply(rows[:limit] if 'startTime' in params else rows[-limit:])
        elif url.path.startswith('/data/futures/um/'):
            f.archive_requests.append(url.path)
            body = f.archive_files.get(url.path)
            self.send_bytes(body if body is not None else b'', 200 if body is not None else 404)
        elif url.path.endswith('/transactions/trc20'):
            address = url.path.split('/')[4]
            window = parse_qs(url.query)
            override = getattr(f, 'tron_index_reply', None)
            if override:
                status, body = override(address, {k: v[0] for k, v in window.items()})
                return self.send_bytes(json.dumps(body).encode(), status, 'application/json')
            records = [{'type': 'Transfer', 'to': address, 'transaction_id': tx}
                       for tx, r in f.tron.items() if r.get('_auto') == address and
                       int(window['min_timestamp'][0]) <= r['blockTimeStamp'] <= int(window['max_timestamp'][0])]
            self.reply({'success': True, 'data': records, 'meta': {}})
        else:
            self.send_error(404)

    def do_POST(self):
        f = self.server.fixture
        req = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        if self.path.endswith('/walletsolidity/getblockbynum'):
            height=req['num']
            self.reply({'blockID':f.tron_genesis} if height==0 else f.tron_blocks.get(height, {}))
            return
        if self.path.endswith('/walletsolidity/gettransactioninfobyid'):
            self.reply(f.tron.get(req['value'], {}))
            return
        m, args = req['method'], req['params']
        if m == 'eth_chainId':
            result = f.eth_chain if self.path == '/eth' else f.tron_chain
        elif m == 'eth_getBlockByNumber':
            height = f.tip if args[0] in ('latest','finalized') else int(args[0], 16)
            if args[0]=='finalized': height=getattr(f,'eth_finalized',height)
            def block_hash(h):
                return getattr(f,'eth_hashes',{}).get(h,'0x'+format(max(0,h),'064x'))
            result = {'number':hex(height),'hash':block_hash(height),'parentHash':block_hash(height-1),
                      'timestamp': hex(f.times.get(height, f.origin + height - 100))}
            if args[1]:
                result['transactions']=[v['transaction'] for v in list(f.eth.values()) if v.get('discover_native') and int(v['receipt']['blockNumber'],16)==height]
        elif m == 'eth_getTransactionReceipt':
            result = f.eth.get(args[0], {}).get('receipt')
        elif m == 'eth_getTransactionByHash':
            result = f.eth.get(args[0], {}).get('transaction')
        elif m == 'eth_getLogs':
            log_filter = args[0]
            result = [{'transactionHash': tx} for tx, value in f.eth.items()
                      if value.get('auto') == log_filter['topics'][2] and
                      int(log_filter['fromBlock'], 16) <= int(value['receipt']['blockNumber'], 16) <= int(log_filter['toBlock'], 16)]
        else:
            self.send_error(400)
            return
        self.reply({'jsonrpc': '2.0', 'id': req['id'], 'result': result})


def remove_scaled_schema(db):
    # The new bindings reference amend_count and stp_prevented. They are
    # absent from pre-amendment and pre-STP database fixtures.
    if db.execute("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='scaled_legs'").fetchone():
        assert db.execute('SELECT COUNT(*) FROM scaled_orders').fetchone() == (0,)
        db.executescript("""
            DROP TRIGGER scaled_no_amend;
            DROP VIEW scaled_summary;
            DROP VIEW scaled_status;
            DROP TABLE scaled_cancellations;
            DROP TABLE scaled_legs;
            DROP TABLE scaled_orders;
        """)


def remove_account_stream_schema(db):
    """Recreate a database from before the private account feed existed."""
    db.executescript("""
        DROP TRIGGER IF EXISTS account_order_event_open;
        DROP TRIGGER IF EXISTS account_order_event_change;
        DROP TRIGGER IF EXISTS account_order_event_moved;
        DROP TRIGGER IF EXISTS account_order_event_removed;
        DROP VIEW IF EXISTS account_order_details;
        DROP VIEW IF EXISTS account_order_event_input;
        DROP TABLE IF EXISTS account_order_events;
        DROP INDEX IF EXISTS account_ticks_owner_sequence;
    """)


class Instance:
    def __init__(self,sandbox=False, *, tron_lab=None, btc_lab=None, sol_lab=None, legacy_lan=False):
        self.sandbox=sandbox
        self.legacy_lan=legacy_lan
        self.signature_required=False
        self.signers={}
        self.signer_lock=threading.Lock()
        self.sol_lab=sol_lab
        self.tron_lab=tron_lab
        self.btc_lab=btc_lab

    def __enter__(self):
        self.tmp = tempfile.TemporaryDirectory(prefix='exchange-qa-')
        self.path = Path(self.tmp.name)
        self.db = self.path / 'exchange.sqlite3'
        self.eth, self.tron, self.times = {}, {}, {}
        self.device = uuid.uuid4().hex + uuid.uuid4().hex
        self.alert_trades, self.alert_tickers, self.alert_premiums, self.alert_calls = {}, {}, {}, []
        self.chart_requests = []
        self.depth_requests, self.depth_books = [], {}
        self.c2c_reference, self.c2c_reference_status = {}, 503
        self.mark_times, self.mark_requests = {}, 0
        self.perp_prices, self.index_prices, self.perp_times, self.perp_mark_requests = {}, {}, {}, 0
        self.perp_reference_reply = self.spot_reference_reply = None
        self.chart_overrides, self.archive_files, self.archive_requests = {}, {}, []
        self.tron_genesis = '00000000000000001ebf88508a03865c71d452e25f4d51194196a1d22b6653dc'
        self.tron_blocks = {}
        self.tron_heights = count(101)
        self.eth_chain, self.tron_chain = '0x1', '0x2b6653dc'
        self.origin, self.tip = int(time.time()), 100
        self.prices = {'BTC': 60000, 'ETH': 2000, 'BNB': 400, 'SOL': 100}
        self.node = ThreadingHTTPServer(('127.0.0.1', 0), Provider)
        self.node.fixture = self
        threading.Thread(target=self.node.serve_forever, daemon=True).start()
        provider = 'http://127.0.0.1:'+str(self.node.server_port)
        with socket.socket() as s:
            s.bind(('127.0.0.1', 0))
            port = s.getsockname()[1]
        self.base = 'http://127.0.0.1:'+str(port)
        self.env = {**{k:v for k,v in os.environ.items() if not k.startswith(('EXCHANGE_C2C_BOND_HOLD_SECONDS','EXCHANGE_SMTP_','EXCHANGE_WITHDRAW_', 'EXCHANGE_ETH_PAYOUT_', 'EXCHANGE_BSC_PAYOUT_', 'EXCHANGE_TRON_', 'EXCHANGE_BTC_', 'EXCHANGE_SOL_', 'SOL_RPC_URL', 'BTC_RPC_', 'TRON_SOLIDITY_', 'TRON_JSONRPC_'))}, 'EXCHANGE_MAIL_PICKUP': str(self.path/'mailbox'), 'EXCHANGE_DB': str(self.db), 'EXCHANGE_BIND': '127.0.0.1:'+str(port),
                    'C2C_REFERENCE_ORIGIN': provider, 'INDEX_ORIGIN': provider, 'FUTURES_MARKET_ORIGIN': provider, 'FUTURES_ARCHIVE_ORIGIN': provider, 'ETH_RPC_URL': provider+'/eth', 'TRON_API_URL': provider+'/tron',
                    'TRON_PRO_API_KEY': ''}
        if self.sol_lab is not None:
            self.env.update(self.sol_lab,EXCHANGE_SOL_LAB_DB=str(self.db),EXCHANGE_SOL_LAB_BIND='127.0.0.1:'+str(port))
        elif self.btc_lab is not None:
            self.env.update(self.btc_lab,EXCHANGE_BTC_REGTEST_DB=str(self.db),EXCHANGE_BTC_REGTEST_BIND='127.0.0.1:'+str(port))
        elif self.tron_lab is not None:
            self.env.update(self.tron_lab, EXCHANGE_TRON_LAB_DB=str(self.db),EXCHANGE_TRON_LAB_BIND='127.0.0.1:'+str(port))
        elif self.sandbox:
            self.env.update(EXCHANGE_SANDBOX_DB=str(self.db),EXCHANGE_SANDBOX_BIND='127.0.0.1:'+str(port))
        else:
            self.cli('init-staff')
        self.start()
        filename='SOL验证链工作台账户.txt' if self.sol_lab is not None else 'BTC回归工作台账户.txt' if self.btc_lab is not None else '私链工作台账户.txt' if self.tron_lab is not None else '联调工作台账户.txt' if self.sandbox else '初始工作台账户.txt'
        creds=(self.path/filename).read_text()
        self.staff={role:{'login':u,'password':p} for role,u,p in re.findall(r'([^\n]+)\n账号 (\S+)\n密码 (\S+)',creds)}
        for row in self.staff.values():
            email=row['login']+'@staff.test'
            payload={**row,'email':email}
            self.api('/auth/migrate',data={**payload,**self.email_proof('migrate',payload)})
            row['login']=email
            row['email']=email
        return self

    def cli(self, *args):
        subprocess.run([str(BIN), *args], env=self.env, check=True, stdout=subprocess.DEVNULL)

    def start(self):
        mode='serve-sol-lab' if self.sol_lab is not None else 'serve-btc-regtest' if self.btc_lab is not None else 'serve-tron-lab' if self.tron_lab is not None else 'serve-c2c-sandbox' if self.sandbox else 'serve-lan' if self.legacy_lan else 'serve'
        self.process = subprocess.Popen([str(BIN), mode], env=self.env, stdout=subprocess.DEVNULL)
        deadline = time.monotonic() + 25
        try:
            while time.monotonic() < deadline:
                if self.process.poll() is not None:
                    raise RuntimeError('Rust server exited before listening')
                try:
                    health = self.api('/health')
                    if health['status'] == 'ok':
                        self.signature_required = health.get('deviceSignatureRequired', False)
                        if mode == 'serve' and 'deviceSignatureRequired' not in health:
                            self.signature_required = self.previous_server_supports_signing()
                        return
                except (URLError, TimeoutError):
                    pass
                time.sleep(.05)
            raise RuntimeError('Rust server did not start')
        except BaseException:
            self.stop()
            raise

    def stop(self):
        self.process.terminate()
        self.process.wait(timeout=5)

    def previous_server_supports_signing(self):
        # Use real device identities across financial migrations from releases
        # that already supported signatures but did not announce a policy.
        key = SignedClient(self)
        data = json.dumps({'publicKey':key.public}).encode()
        request = Request(self.base+'/api/auth/device-challenges',data=data,
                          headers={'Content-Type':'application/json'})
        try:
            with urlopen(request,timeout=5) as response:
                return bool(json.load(response)['nonces'])
        except HTTPError as error:
            if error.code in (404,405):
                return False
            raise

    def __exit__(self, *args):
        self.stop()
        self.node.shutdown()
        self.node.server_close()
        self.tmp.cleanup()

    def email_proof(self, purpose, payload, device=None, token=''):
        c=self.api('/auth/challenge',token,data={**payload,'purpose':purpose},device=device)
        body=(self.path/'mailbox'/(c['challenge']+'.eml')).read_text()
        code=re.search(r'验证码 (\d{8})',body).group(1)
        return {'code':code,'challenge':c['challenge']}

    def signup(self, credentials, device=None):
        return self.api('/register',data={**credentials,**self.email_proof('register',credentials,device)},device=device)

    def request_headers(self, path, method, body=b'', token='', nonce=None, device=None, help_access=None):
        device = self.device if device is None else device
        headers = {'Content-Type':'application/json'}
        if help_access is not None:
            headers['X-Protection-Access']=help_access
        if token:
            headers['Authorization'] = 'Bearer '+token
        if nonce:
            headers['Idempotency-Key'] = nonce
        if not self.signature_required:
            headers['X-Device-Key'] = device
            return headers
        if (not device or path == '/auth/device-challenges' or
            not (token or help_access or path.startswith('/auth/') or path in ('/login','/register'))):
            return headers
        with self.signer_lock:
            if device not in self.signers:
                self.signers[device] = SignedClient(self), [], 0
            signer, tickets, expiry = self.signers[device]
            if not tickets or time.monotonic() >= expiry:
                issued = self.api('/auth/device-challenges', data={'publicKey':signer.public})
                tickets = issued['nonces']
                self.signers[device] = signer, tickets, time.monotonic()+issued['lifetimeSeconds']-2
            challenge = tickets.pop()
        return signer.headers(challenge, method, path, body or b'', token, nonce or '', help_access or '')

    def api(self, path, token='', data=None, nonce=None, want=200, device=None, help_access=None):
        raw = None if data is None else json.dumps(data).encode()
        for attempt in range(2):
            headers = self.request_headers(path, 'GET' if raw is None else 'POST', raw, token, nonce, device, help_access)
            req = Request(self.base+'/api'+path, headers=headers, data=raw)
            try:
                response = urlopen(req, timeout=12)
            except HTTPError as e:
                response = e
            with response:
                status, body = response.status, json.load(response)
            if (attempt or status != 428 or 'X-Device-Signature' not in headers
                    or body.get('code') != 'DEVICE_CHALLENGE_EXPIRED'):
                break
            # A recovered ledger can have a fresh challenge store at the same
            # address. Match the shipping client's one retry with the same intent.
            with self.signer_lock:
                self.signers[self.device if device is None else device][1].clear()
        if status not in (want if isinstance(want, tuple) else (want,)):
            raise AssertionError(f'{path} expected {want}, got {status}: {body.get("error") if isinstance(body, dict) else status}')
        return body

    def cmd(self, token, kind, *, want=200, nonce=None, **fields):
        return self.api('/command', token, {'kind':kind, **fields}, nonce or uuid.uuid4().hex, want)

    def release_proof(self, seller, order, nonce, device=None):
        challenge=self.api('/c2c/releases/challenge',seller,{'order':order},nonce,device=device)
        letter=(self.path/'mailbox'/(challenge['challenge']+'.eml')).read_text()
        assert order in letter and '确认 C2C 放币' in letter
        return {'challenge':challenge['challenge'],'code':re.search(r'验证码 (\d{8})',letter).group(1)}

    def release(self, seller, order):
        nonce=uuid.uuid4().hex
        return self.cmd(seller,'p2p_step',id=order,step='release',nonce=nonce,
                        verification=self.release_proof(seller,order,nonce))

    def allocate(self, user, net, raw):
        address = '0x'+raw if net == 'ERC20' else tron_address(raw)
        self.cli('add-address', net, address)
        assert self.cmd(user, 'address', network=net)['address'] == address
        return address

    def transfer_event(self, net, raw, amount, *, native=False, success=True, contract=None, auto=False, tron_time_ms=None):
        raw_tx = uuid.uuid4().bytes
        txid = hashlib.sha256(raw_tx).hexdigest()
        evm = net == 'ERC20'
        contract = contract or (ETH_TOKEN if evm else TRON_TOKEN)
        prefix = '0x' if evm else ''
        to = prefix+'0'*24+raw
        log = {'address':prefix+contract, 'topics':[prefix+TRANSFER,prefix+'0'*64,to],
               'data':prefix+format(int(Decimal(str(amount))*10**6),'064x'), 'logIndex':'0x3'}
        if evm:
            txid = '0x'+txid
            self.tip += 1
            height = self.tip
            self.times[height] = int(time.time())
            block_hash = '0x'+format(height,'064x')
            dest = '0x'+(raw if native else contract)
            receipt = {'transactionHash':txid, 'status':'0x1' if success else '0x0', 'blockNumber':hex(height),
                       'blockHash':block_hash, 'from':'0x'+'c7'*20, 'to':dest, 'logs':[] if native else [log]}
            self.eth[txid] = {'receipt':receipt, 'auto':to if auto and not native else None, 'discover_native':auto and native,
                              'transaction':{'hash':txid, 'blockHash':block_hash, 'blockNumber':hex(height), 'to':dest, 'from':'0x'+'c7'*20,
                                             'value':hex(int(Decimal(str(amount))*10**18)) if native else '0x0'}}
        else:
            height = next(self.tron_heights)
            stamp = tron_time_ms if tron_time_ms is not None else int(time.time()*1000)
            self.tron_blocks[height] = {
                'blockID':f'{height:016x}'+hashlib.sha256(raw_tx).hexdigest()[16:],
                'block_header':{'raw_data':{'number':height,'timestamp':stamp}},
                'transactions':[{'txID':txid,'raw_data_hex':raw_tx.hex(),'ret':[{'contractRet':'SUCCESS' if success else 'REVERT'}]}],
            }
            self.tron[txid] = {'id':txid, 'blockNumber':height, 'blockTimeStamp':stamp,
                               'receipt':{'result':'SUCCESS' if success else 'REVERT'}, 'log':[log],
                               '_auto':tron_address(raw) if auto else None}
        return txid

    def verify(self, user, net, txid, want=200):
        return self.api('/deposits/verify', user, {'network':net,'txid':txid}, want=want)
