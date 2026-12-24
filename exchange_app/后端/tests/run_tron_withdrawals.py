"""Run the real TRC20 path on a disposable one-validator java-tron network."""
import json
import os
import re
import socket
import sqlite3
import subprocess
import tempfile
import time
import uuid
from contextlib import ExitStack, closing, contextmanager
from decimal import Decimal
from pathlib import Path
from urllib.error import URLError
from urllib.request import ProxyHandler, Request, build_opener

from fixture import BIN, Instance, tron_address
from test_platform import PlatformCase

FIXTURE = Path(__file__).parent / 'fixtures/tron-validator.cjs'
LOCAL = build_opener(ProxyHandler({}))


def sdk(folder, action, *args):
    return subprocess.check_output(['node', FIXTURE, folder, action, *map(str, args)],
                                   text=True, timeout=75).strip()


@contextmanager
def private_node():
    jar = Path(os.environ['JAVA_TRON_JAR']).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix='exchange-private-tron-') as temp, ExitStack() as stack:
        folder = Path(temp)
        with ExitStack() as ports:
            network = {}
            for name in ('http', 'solid', 'grpc', 'fullgrpc', 'p2p', 'backup', 'jsonport'):
                s = ports.enter_context(socket.socket())
                s.bind(('127.0.0.1',0))
                network[name] = s.getsockname()[1]
            (folder/'node.json').write_text(json.dumps(network))
            sdk(folder, 'configure')
        log = stack.enter_context((folder/'validator.log').open('wb'))
        java = subprocess.Popen([os.environ.get('JAVA_BIN','java'), '-Xms256m','-Xmx1100m',
                                 '-XX:ActiveProcessorCount=4','-jar',jar,'-c',folder/'private.conf',
                                 '--witness','-d',folder/'chain'],cwd=folder,stdin=subprocess.DEVNULL,stdout=log,stderr=log)
        try:
            url = 'http://127.0.0.1:'+str(network['solid'])+'/walletsolidity/getnowblock'
            for _ in range(140):
                if java.poll() is not None: raise RuntimeError('Private validator exited during startup')
                try:
                    with LOCAL.open(Request(url,data=b'{}',headers={'Content-Type':'application/json'}),timeout=1) as r:
                        if json.load(r)['block_header']['raw_data'].get('number',0)>1: break
                except (URLError,KeyError,TimeoutError): pass
                time.sleep(.5)
            else: raise RuntimeError('Private validator did not produce solid blocks')
            sdk(folder,'setup')
            yield folder
        finally:
            if java.poll() is None:
                java.terminate()
                try: java.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    java.kill();java.wait()


def settings(folder):
    n = json.loads((folder/'node.json').read_text())
    lab = json.loads((folder/'token-lab.json').read_text())
    url = 'http://127.0.0.1:'
    return lab, {
        'TRON_API_URL':url+str(n['http']),'TRON_SOLIDITY_API_URL':url+str(n['solid']),
        'TRON_JSONRPC_URL':url+str(n['jsonport'])+'/jsonrpc','TRON_SOLIDITY_GRPC_URL':url+str(n['grpc']),
        'EXCHANGE_TRON_LAB_GENESIS':lab['genesis'],'EXCHANGE_TRON_LAB_CONTRACT':lab['contract'],
        'EXCHANGE_TRON_PAYOUT_ADDRESS':lab['source'],'EXCHANGE_TRON_PAYOUT_MAX_FEE_SUN':'200000000',
        'EXCHANGE_TRON_PAYOUT_TTL_SECONDS':'75','EXCHANGE_WITHDRAW_USDT_TRC20_FEE':'0.5',
    }


def sign(f, folder, pkg):
    file = f.path/(pkg['intent']['withdrawal']+'.json')
    file.write_text(json.dumps(pkg))
    return json.loads(subprocess.check_output([BIN,'sign-withdrawal',file,folder/'wallet-v3.json',f.path/'approval.pub'],
                      env={**f.env,'EXCHANGE_SIGNER_PASSWORD_FILE':str(folder/'wallet-pass')},timeout=40))


def exercise(folder):
    lab, env = settings(folder)
    with Instance(tron_lab=env) as f:
        case=PlatformCase();case.f=f
        admin=f.api('/login',data=f.staff['平台管理员'])['token']
        (f.path/'approval.pub').write_bytes(subprocess.check_output([BIN,'withdrawal-approval-key'],env=f.env))
        def account(label, units, mint=False):
            who,uid,_=case.user('tron-'+label)
            destination=tron_address(uuid.uuid4().hex+'a1'*4)
            f.cli('add-tron-lab-address',destination)
            assert f.cmd(who,'address',network='TRC20')['address']==destination
            if label == 'payout':
                f.stop()
            before=int(sdk(folder,'balance',destination))
            h=sdk(folder,'mint' if mint else 'transfer',destination,units)
            if label == 'payout':
                f.start()
            expected=Decimal(units)/10**6
            assert int(sdk(folder,'balance',destination))-before == units
            case.wait_for(lambda:case.wallet(who)==expected,100)
            rows=f.api('/deposits/history?network=TRC20&asset=USDT',who)['items']
            assert len(rows)==1 and rows[0]['txid']==h and Decimal(rows[0]['amount'])==expected
            proof=rows[0]
            assert proof['solidStatus']=='verified'
            def solid(method,data):
                req=Request(env['TRON_SOLIDITY_API_URL']+'/walletsolidity/'+method,data=json.dumps(data).encode(),
                            headers={'Content-Type':'application/json'})
                with LOCAL.open(req,timeout=5) as response: return json.load(response)
            original=solid('gettransactioninfobyid',{'value':h})
            header=solid('getblockbynum',{'num':proof['height']})
            assert original['blockNumber']==proof['height'] and original['blockTimeStamp']//1000==proof['blockTime']
            assert header['blockID']==proof['blockHash'] and original['receipt']['result']=='SUCCESS'
            key=dict(type='deposit',network='TRC20',id=h,index=proof['index'])
            customer=f.api('/tickets/receipt',who,key)['current']
            assert customer['blockHash']==proof['blockHash'] and customer['amount']==proof['amount'] and customer['solidStatus']=='verified'
            assert f.verify(who,'TRC20',h)['new']==0
            scan=f.api('/staff/overview',admin)['tronDepositScan']
            assert scan['source']=='solidBlocks' and scan['enabled'] and scan['lastReceiptHeight']>=proof['height']
            assert scan['lastVerifiedBlock']>=proof['height'] and scan['pendingReceipts']==0
            print('Automatically credited solid TRC20',expected,'USDT at block',proof['height'],flush=True)
            return who
        def approve(who, amount):
            r=f.api('/withdrawals/challenge',who,{'network':'TRC20','asset':'USDT','amount':amount,
                    'fee':'0.5','address':lab['to']},uuid.uuid4().hex)
            code=re.search(r'验证码 (\d{8})',(f.path/'mailbox'/(r['challenge']+'.eml')).read_text()).group(1)
            route='/withdrawals/'+r['item']['id']
            f.api(route+'/confirm',who,{'challenge':r['challenge'],'code':code})
            pkg=f.api(route+'/prepare',admin,{'action':'approve','revision':0})
            assert pkg['intent']['genesis']==lab['genesis'] and pkg['intent']['token']==lab['contract']
            return route,pkg
        def terminal(who, route, state):
            case.wait_for(lambda:f.api(route,who)['item']['state']==state,110)
            receipt=f.api(route,who)['item']
            proof=json.loads(subprocess.check_output([BIN,'verify-tron-withdrawal',receipt['id']],env=f.env,timeout=40))
            assert proof['txHash']==receipt['txHash'] and proof['solidHash']==receipt['blockHash']
            assert proof['outcome']==receipt['tronStage'] and proof['checkedBlocks']>0
            return receipt
        who=account('payout',80000000)
        outside=account('external',20000000)
        stopped=account('expiry',20000000)
        shortfall=int(sdk(folder,'balance',lab['source']))//10**6+10
        reverted=account('revert',(shortfall+1)*10**6,mint=True)
        from withdrawal_book_fixture import change, entry, settings as book_settings
        whitelisted=change(f,who,dict(action='add',revision=0,entry=entry(lab['to'],network='TRC20',label='TRON 固化收款')))
        change(f,who,book_settings(1,True))
        before=int(sdk(folder,'balance',lab['to']))
        route,pkg=approve(who,'12.345678')
        seal=sign(f,folder,pkg)
        for _ in range(2):
            assert f.api(route+'/signed',admin,seal)['txHash']==pkg['signingHash']
        paid=terminal(who,route,'done')
        assert paid['addressAuthorization']['entry']==whitelisted['entry']['id'] and paid['addressAuthorization']['revision']==2
        assert paid['tronStage']=='paid' and int(sdk(folder,'balance',lab['to']))-before==12345678
        assert case.wallet(who)==Decimal('67.154322')
        print('Solid TVM transfer of 12.345678 USDT; credited net, chain fee and approval verified',flush=True)
        ext,pkg=approve(outside,'1.125')
        external_hash=pkg['signingHash']
        signed=sign(f,folder,pkg)
        f.api(ext+'/prepare',admin,{'action':'void','revision':1,'reason':'停止平台广播'})
        raw=f.path/'external.hex';raw.write_text(signed['raw'])
        assert sdk(folder,'broadcast',raw)==pkg['signingHash']
        f.stop();f.start()
        assert terminal(outside,ext,'done')['broadcastStopped']
        assert case.wallet(outside)==Decimal('18.375')
        fail,fp=approve(reverted,str(shortfall))
        f.api(fail+'/signed',admin,sign(f,folder,fp))
        failed=terminal(reverted,fail,'refunded')
        assert failed['tronStage']=='failed' and int(failed['networkFee'])>0 and case.wallet(reverted)==shortfall+1
        exp,ep=approve(stopped,'1.125')
        e_seal=sign(f,folder,ep)
        f.api(exp+'/prepare',admin,{'action':'void','revision':1,'reason':'停止平台广播'})
        assert case.wallet(stopped,'withdrawal',field='held')==Decimal('1.625')
        f.api(exp+'/signed',admin,e_seal,want=422)
        assert ep['signingHash'] != external_hash
        f.stop()
        with socket.socket() as offline:
            offline.bind(('127.0.0.1',0))
            # Keep the unlistened port reserved while a genuine solid chain advances.
            f.env['TRON_SOLIDITY_GRPC_URL']='http://127.0.0.1:'+str(offline.getsockname()[1])
            f.start()
            while time.time() <= ep['intent']['expiresMs']/1000+3: time.sleep(.5)
            assert f.api(exp,stopped)['item']['state']=='sign'
            assert case.wallet(stopped,'withdrawal',field='held')==Decimal('1.625')
            f.stop()
        f.env['TRON_SOLIDITY_GRPC_URL']=env['TRON_SOLIDITY_GRPC_URL']
        f.start()
        expired=terminal(stopped,exp,'refunded')
        assert expired['tronStage']=='expired' and expired['networkFee']=='0' and case.wallet(stopped)==20
        assert case.wallet(stopped,'withdrawal',field='held')==0 and int(sdk(folder,'balance',lab['to']))-before==13470678
        # Replay against an altered disposable copy using the independent node.
        damaged=f.path/'changed-fee.sqlite3'
        with closing(sqlite3.connect(f.db)) as source, closing(sqlite3.connect(damaged)) as target:
            source.backup(target)
            with target:
                target.execute('UPDATE tron_payout_intents SET burned_sun=burned_sun+1 WHERE wid=?',(paid['id'],))
        checked=subprocess.run([BIN,'verify-tron-withdrawal',paid['id']],env={**f.env,'EXCHANGE_DB':str(damaged)},
                               capture_output=True,timeout=30)
        assert checked.returncode!=0 and '实际到账或链上费用与账本不同' in checked.stderr.decode()
        for cmd in ('audit-withdrawals','audit-c2c','audit-wallets'): f.cli(cmd)
        assert f.api('/withdrawals/reconciliation',admin)['summary']['mismatches']==0
        case.tearDown()
        print('External broadcast after stop/restart, TVM revert, node outage across expiry, non-inclusion and independent tamper detection verified',flush=True)


if __name__=='__main__':
    with private_node() as node_dir: exercise(node_dir)
