"""Recover real local-chain deposits, C2C escrow and an independently signed payout across a host handoff."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
from threading import Barrier,Event
import json
import re
import sqlite3
import subprocess
import time
import uuid

from fixture import BIN, Instance
from load_market import stats
from run_account_protection import prepare
from run_evm_withdrawals import PayoutLab
from run_insurance_settlements import FundedExchange
from test_ledger_recovery import command
from test_platform import PlatformCase


def wait_for(fn, seconds=45):
    end=time.monotonic()+seconds
    while time.monotonic()<end:
        result=fn()
        if result:return result
        time.sleep(.04)
    raise AssertionError('Timed out waiting for recovery checkpoint or transaction')


def keys(f):
    key=f.path/'offline.agekey'
    return key,command(f,'ledger-recovery-key',key)['recipient'],command(f,'ledger-backup-authority')['authority']


def handoff(f,key,recipient,pin,while_offline=None):
    # The original service is stopped by the caller. The final archive is written to a separate directory.
    original=f.db
    sealed=command(f,'fence-ledger')
    assert sealed['state']=='fenced'
    final=f.path/'final-archive'
    snapshot=command(f,'backup-ledger',recipient,final)
    if while_offline:while_offline()
    destination=f.path/'recovered-host'
    restored=command(f,'restore-ledger',final,pin,key,destination)
    activation=command(f,'authorize-ledger-handoff',final/'receipt.json',restored['target'])
    authorization=f.path/'handoff.json'
    authorization.write_text(json.dumps(activation))
    f.db=destination/'exchange.sqlite3';f.env['EXCHANGE_DB']=str(f.db)
    if 'EXCHANGE_SANDBOX_DB' in f.env:
        f.env['EXCHANGE_SANDBOX_DB']=str(f.db)
    assert command(f,'activate-ledger',authorization)['activatedGeneration']==2
    command(f,'init-staff',db=original,ok=False)
    f.start()
    return snapshot['checkpoint']


def trading_and_escrow():
    with ExitStack() as stack:
        e=FundedExchange(stack,capacity=24)
        f,case=e.f,e.case
        customer,uid,_,counter,escrow=prepare(e)
        key,recipient,pin=keys(f)
        with closing(sqlite3.connect(f.db)) as db:
            tx=db.execute("SELECT txid FROM deposits WHERE uid=? AND asset='USDT'",(uid,)).fetchone()[0]
        writers,rounds=12,96
        maker,_,_=e.trader('recovery-market-maker',3000)
        tokens=[e.trader('recovery-taker-'+str(i),200)[0] for i in range(writers)]
        total=writers*rounds
        e.order(maker,'sell',Decimal('.1')*total,100)
        storage=f.path/'replica';work=f.path/'private-scratch';work.mkdir(mode=0o700)
        with (f.path/'follower.log').open('w') as log:
            follow=subprocess.Popen([str(BIN),'follow-ledger',recipient,str(storage),'1'],env={**f.env,'EXCHANGE_BACKUP_WORKDIR':str(work)},stdout=log,stderr=log)
            try:
                def snapshots():
                    assert follow.poll() is None,'follower exited'
                    return [(p,json.loads(p.read_text())['data']) for p in sorted(storage.glob('checkpoint-*/receipt.json'))]
                wait_for(lambda:snapshots())
                go=Event();half=Barrier(writers+1);retry=[]
                def trade(i):
                    latencies=[]
                    for j in range(rounds):
                        if j==12:
                            half.wait(timeout=60);assert go.wait(60)
                        order=dict(venue='perp',symbol='SOL',type='limit',side='buy',quantity='0.1',price='100',leverage=10)
                        nonce=uuid.uuid4().hex
                        start=time.monotonic();r=f.cmd(tokens[i],'order',nonce=nonce,**order);latencies.append((time.monotonic()-start)*1000)
                        assert r['state']=='filled'
                        if j==0:retry.append((tokens[i],nonce,order,r))
                    return latencies
                with ThreadPoolExecutor(writers) as pool:
                    trades=[pool.submit(trade,i) for i in range(writers)]
                    try:
                        half.wait(timeout=60)
                        # The SQLite source transaction is pinned before the scratch database is created.
                        wait_for(lambda:list(work.glob('.ledger-staging-*/exchange.sqlite3')))
                    finally:go.set()
                    def overlapping():
                        for _,r in snapshots():
                            if 0<r['through']['fill']<total:
                                with closing(sqlite3.connect(f.db)) as db:
                                    fills=db.execute('SELECT count(*) FROM fills').fetchone()[0]
                                if fills>r['through']['fill']:return (r['through']['fill'],fills)
                        return None
                    captured,at_publication=wait_for(overlapping)
                    measured=[v for future in trades for v in future.result()]
                all_cuts=wait_for(lambda: [(p,x) for p,x in snapshots() if x['through']['fill']==total])
                assert all_cuts
                checkpoint_count=len(snapshots())
            finally:
                follow.terminate();follow.wait(timeout=10)
        assert Path(str(f.db)+'-wal').stat().st_size>0
        f.process.kill();f.process.wait(timeout=10)
        f.start()
        for token,nonce,order,result in retry:assert f.cmd(token,'order',nonce=nonce,**order)==result
        assert f.api('/staff/overview',e.admin)['counts']['fills']==total
        assert f.api('/staff/ledger/audit',e.admin)['mismatches']==0
        f.stop();final=handoff(f,key,recipient,pin)
        assert final['through']['fill']==total
        assert f.verify(customer,'ERC20',tx)['new']==0
        assert case.wallet(customer,'funding','USDT','held')==Decimal(50)  # 40 advertised and 10 escrowed
        assert case.wallet(customer,'merchant_bond','USDT','held')==Decimal(50)
        assert case.wallet(customer,'spot','USDT','held')==Decimal(190)
        before=case.wallet(counter)
        nonce=uuid.uuid4().hex;proof=f.release_proof(customer,escrow,nonce)
        release=dict(id=escrow,step='release',verification=proof)
        assert f.cmd(customer,'p2p_step',nonce=nonce,**release)==f.cmd(customer,'p2p_step',nonce=nonce,**release)
        assert case.wallet(counter)==before+10
        sell=dict(venue='spot',symbol='ETH',side='sell',type='limit',quantity='0.1',price='1900')
        nonce=uuid.uuid4().hex;fill=f.cmd(counter,'order',nonce=nonce,**sell)
        assert fill['state']=='filled' and f.cmd(counter,'order',nonce=nonce,**sell)==fill
        assert case.wallet(customer,'spot','ETH')==Decimal('.1')
        assert case.wallet(customer,'merchant_bond','USDT','held')==50
        f.cli('audit-wallets');f.cli('audit-c2c');f.cli('audit-trade-fees');case.tearDown()
        print(json.dumps(dict(clients=writers,perpFills=total,checkpointCount=checkpoint_count,
            intermediateFills=captured,committedWhenObserved=at_publication,order=stats(measured),restoredSpotFillETH='0.1',
            releasedEscrowUSDT=10,retainedBondUSDT=50,duplicateDeposits=0,duplicateFills=0,mismatches=0)),flush=True)


def externally_broadcast_payout():
    with Instance() as f:
        lab=PayoutLab(f);case=PlatformCase();case.f=f
        try:
            key,recipient,pin=keys(f)
            token,_,_=case.user('restored-withdrawal')
            admin=f.api('/login',data=f.staff['平台管理员'])['token']
            node=lab.eth;receive='0x'+uuid.uuid4().hex+'91'*4
            f.cli('add-address','ERC20',receive);assert f.cmd(token,'address',network='ERC20')['address']==receive
            # Mine after address allocation even when the private chain is still on its genesis second.
            previous=int(node.call('eth_getBlockByNumber','latest',False)['timestamp'],16)
            node.call('evm_setNextBlockTimestamp',max(previous+1,int(time.time())))
            tx=node.send_asset('ETH',receive,1);node.finalize();assert f.verify(token,'ERC20',tx)['new']==1
            asked=f.api('/withdrawals/challenge',token,{'network':'ERC20','asset':'ETH','amount':'0.125','fee':'0.001','address':node.dest},uuid.uuid4().hex)
            letter=(f.path/'mailbox'/(asked['challenge']+'.eml')).read_text()
            path='/withdrawals/'+asked['item']['id']
            code=re.search(r'验证码 (\d{8})',letter).group(1)
            assert f.api(path+'/confirm',token,{'challenge':asked['challenge'],'code':code})['state']=='review'
            package=f.api(path+'/prepare',admin,{'action':'approve','revision':0})
            signed=lab.sign(package,http=False)
            before=node.received('ETH')
            # Broadcast once on the independent node, keeping the known transaction in the recovered database.
            assert f.api(path+'/signed',admin,signed)['txHash']==signed['txHash']
            wait_for(lambda:node.call('eth_getTransactionByHash',signed['txHash']))
            f.stop()
            handoff(f,key,recipient,pin,lambda:lab.mine_payout('ETH',signed['txHash']))
            wait_for(lambda:f.api(path,token)['item']['state']=='done')
            assert node.received('ETH')-before==125000000000000000
            assert f.verify(token,'ERC20',tx)['new']==0
            assert f.api('/withdrawals/reconciliation',admin)['summary']['mismatches']==0
            f.cli('audit-wallets');case.tearDown()
            print(json.dumps(dict(finalizedWhilePrimaryOfflineETH='0.125',restoredPayouts=1,duplicatePayouts=0,mismatches=0)),flush=True)
        finally:lab.close()


if __name__=='__main__':
    trading_and_escrow()
    externally_broadcast_payout()
