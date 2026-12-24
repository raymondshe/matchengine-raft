"""Exercise more than one automatic settlement batch with two independent workers."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
import json
import sqlite3
import time

from fixture import Instance
from test_c2c_incoming import second_service
from test_platform import PlatformCase
from test_earn import terms, deposit, key, YEAR, SCALE


def main():
    case=PlatformCase()
    case.sandbox=True
    with Instance(sandbox=True) as f:
        case.f=f
        admin=f.api('/login',data=f.staff['平台管理员'])['token']
        f.cmd(admin,'sandbox_admin_fund')
        customers=[]
        for i in range(40):
            token,uid,_=case.user(f"earn-multi-{i}")
            f.cmd(token,'sandbox_fund')
            customers.append((token,uid))
        with second_service(f) as peer,ThreadPoolExecutor(12) as pool:
            campaign=f.cmd(admin,'earn_publish',**terms(cap='4000',personal='100',minutes=1,bps=876))
            p=campaign['product']
            def hold(i):
                token,uid=customers[i]
                first,second=(f,peer) if i%2 else (peer,f)
                args=deposit(p,'100')
                nonce=key()
                r=first.cmd(token,'earn_subscribe',**args,nonce=nonce)
                assert r==second.cmd(token,'earn_subscribe',**args,nonce=nonce)
                return uid,r
            entries=dict(pool.map(hold,range(len(customers))))
            info=f.api('/earn',admin)['products'][0]
            assert info['state']=='full' and info['holders']==40 and info['remaining']=='0'
            case.wait_for(lambda:not f.api('/earn',admin)['products'],seconds=78)
            delay=time.time()-campaign['ends']
            with closing(sqlite3.connect(f.db)) as db:
                settled=db.execute("SELECT uid,amount,reward,through FROM earn_events WHERE op='mature'").fetchall()
                assert len(settled)==len(set(uid for uid,*_ in settled))==40
                assert db.execute("SELECT count(*) FROM earn_events").fetchone()==(82,)
                for uid,principal,reward,through in settled:
                    assert principal==100*SCALE and through==campaign["ends"]
                    assert reward==principal*876*(through-entries[uid]['created'])//(YEAR*10000)
                    funds=dict(db.execute("SELECT wallet,free FROM wallets WHERE uid=? AND asset='USDT'",(uid,)))
                    assert (funds['funding'],funds['earn'],funds['spot'])==(900*SCALE,0,principal+reward)
            paid=sum(r[2] for r in settled)
            assert case.wallet(admin)==1000-D(paid)/SCALE and case.wallet(admin,'earn_budget')==0
            assert peer.api('/staff/ledger/audit',admin)['mismatches']==0
            case.tearDown()
            f.cli('audit-wallets')
            print(json.dumps(dict(users=40,subscriptions=40,replays=40,workers=2,returns=40,
                  paid=format(D(paid)/SCALE,'f'),elapsedAfterDeadline=round(delay,2),events=82,mismatches=0)))

if __name__=='__main__':
    main()
