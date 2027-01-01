"""Concurrent real Solana withdrawals, internal transfers and private receipt reads on an isolated validator."""
import argparse
import json
import sqlite3
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from threading import Barrier

from fixture import BIN, Instance
from load_market import stats
from run_sol_withdrawals import Validator, authorized, signed, until
from test_platform import PlatformCase


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--owners',type=int,choices=(4,8,16,32),default=8)
    parser.add_argument('--rounds',type=int,default=60)
    args=parser.parse_args();n=args.owners
    if not 1<=args.rounds<=500:parser.error('rounds must be 1–500')
    with tempfile.TemporaryDirectory(prefix='sol-payout-load-') as work, ExitStack() as stack:
        v=Validator(work,nonce_count=n);stack.callback(v.close)
        f=stack.enter_context(Instance(sol_lab=v.route()))
        case=PlatformCase();case.f=f
        admin=f.api('/login',data=f.staff['平台管理员'])['token']
        (f.path/'approval.pub').write_bytes(subprocess.check_output([BIN,'withdrawal-approval-key'],env=f.env))
        owners=[]
        for index in range(n):
            t,_,_=case.user('sol-load-'+str(index))
            _,dep=v.key('deposit'+str(index));_,to=v.key('receiver'+str(index))
            f.cli('add-sol-lab-address',dep);assert f.cmd(t,'address',network='SOL')['address']==dep
            origin=v.pay(dep,'.5');owners.append((t,to,origin))
        for t,to,origin in owners:
            until(lambda:v.rpc('getTransaction',origin,{'encoding':'base64','commitment':'finalized','maxSupportedTransactionVersion':1}))
            f.verify(t,'SOL',origin);assert case.wallet(t,'funding','SOL')==Decimal('.5')
        with ThreadPoolExecutor(n) as pool:
            ids=list(pool.map(lambda actor:authorized(case,actor[0],actor[1],'0.1'),owners))
        def prepare(wid):
            start=time.perf_counter()
            pkg=f.api('/withdrawals/'+wid+'/prepare',admin,{'action':'approve','revision':0})
            return pkg,1000*(time.perf_counter()-start)
        with ThreadPoolExecutor(n) as pool:
            prepared=list(pool.map(prepare,ids))
            signatures=list(pool.map(lambda p:signed(f,v,p[0]),prepared))
        assert len({p['intent']['nonceAccount'] for p,_ in prepared})==n
        assert len({sig['txHash'] for sig in signatures})==n
        gate=Barrier(n*3+1)
        def client(i):
            index=i%n;t=owners[index][0];wid=ids[index];gate.wait(20)
            times=[]
            def timed(fn):
                start=time.perf_counter();r=fn();times.append((time.perf_counter()-start)*1000);return r
            if i<n:
                sig=signatures[i]
                submit=lambda:f.api('/withdrawals/'+wid+'/signed',admin,{'raw':sig['raw'],'revision':1})
                assert timed(submit)['txHash']==sig['txHash']
                assert timed(submit)['txHash']==sig['txHash']
                return 'attach',times
            if i<2*n:
                for _ in range(args.rounds):
                    timed(lambda:case.move(t,'spot','.001','SOL'))
                    timed(lambda:case.move(t,'funding','.001','SOL',source='spot'))
                return 'transfer',times
            for _ in range(args.rounds*2):
                r=timed(lambda:f.api('/withdrawals/'+wid,t))
                assert r['item']['id']==wid and len(r['attempts'])==1
            return 'receipt',times
        lat={}
        with ThreadPoolExecutor(n*3) as pool:
            jobs=[pool.submit(client,i) for i in range(n*3)]
            begin=time.perf_counter();gate.wait(20)
            for future in jobs:
                label,times=future.result();lat.setdefault(label,[]).extend(times)
            http_seconds=time.perf_counter()-begin
        until(lambda: all(f.api('/withdrawals/'+wid,owners[i][0])['item']['state']=='done' for i,wid in enumerate(ids)),90)
        final_seconds=time.perf_counter()-begin
        for i,(t,to,_) in enumerate(owners):
            assert v.balance(to)==100000000 and case.wallet(t,'funding','SOL')==Decimal('.399')
            assert case.wallet(t,'withdrawal','SOL','held')==0 and case.wallet(t,'spot','SOL')==0
            f.cli('verify-sol-withdrawal',ids[i])
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*),COUNT(DISTINCT signature) FROM sol_payout_versions").fetchone()==(n,n)
            assert db.execute("SELECT COUNT(*) FROM movements WHERE reason='链上提币最终到账'").fetchone()==(n,)
        f.cli('audit-withdrawals');case.tearDown()
        print(json.dumps(dict(owners=n,clients=n*3,withdrawals=n,receivedLamports=n*100000000,
            transfers=len(lat['transfer']),privateReads=len(lat['receipt']),signedSubmissions=len(lat['attach']),
            httpSeconds=round(http_seconds,2),finalizedSeconds=round(final_seconds,2),mismatches=0,
            approval=stats([ms for _,ms in prepared]),latency={k:stats(t) for k,t in lat.items()})))


if __name__=='__main__':main()
