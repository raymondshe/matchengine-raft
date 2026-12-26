"""Thirty-two verified customer devices compete for a finite, funded bid on the same tick."""
import json
import secrets
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier

from fixture import Instance
from load_market import stats
from test_platform import PlatformCase

OWNERS, PER_OWNER, UNIT = 32, 12, 10**8

def main():
    with Instance(sandbox=True) as f:
        case=PlatformCase();case.f=f;case.sandbox=True
        def cmd(account,kind,**params):
            token,device=account
            return f.api('/command',token,dict(kind=kind,**params),uuid.uuid4().hex,device=device)
        def get(account,path):
            return f.api(path,account[0],device=account[1])
        def account(name,funds):
            device=secrets.token_hex(32)
            auth=f.signup(dict(email=name+'@customer.test',password=secrets.token_urlsafe(24),nick=name),device)
            user=(auth['token'],device)
            cmd(user,'sandbox_fund')
            cmd(user,'transfer',asset='USDT',quantity=str(funds),**{'from':'funding','to':'futures'})
            return user
        def order(who,side,quantity,price):
            return cmd(who,'order',venue='perp',symbol='SOL',side=side,type='limit',quantity=str(quantity),price=str(price),leverage=5)
        maker=account('trail-maker',900)
        bid=account('trail-bid',900)
        tape=account('trail-tape',900)
        with ThreadPoolExecutor(8) as pool:
            owners=list(pool.map(lambda i:account('trader-'+str(i),100),range(OWNERS)))
        order(maker,'sell','38.4',100)
        gate=Barrier(OWNERS)
        def open_and_protect(who):
            gate.wait(timeout=20)
            latencies=[]
            for _ in range(PER_OWNER):
                start=time.perf_counter()
                assert order(who,'buy','.1',100)['state']=='filled'
                latencies.append((time.perf_counter()-start)*1000)
            lots=get(who,'/positions/history?state=open&limit=20')['items']
            assert len(lots)==PER_OWNER
            for p in lots:
                cmd(who,'position_exit',strategy='trailing',workingType='contract',sizeMode='all',
                    symbol='SOL',contract=p['id'],callbackRate='2',expectedLatest=None)
            return latencies
        with ThreadPoolExecutor(OWNERS) as pool:
            times=[v for group in pool.map(open_and_protect,owners) for v in group]
        def trade(price):
            order(tape,'buy','.1',price)
            order(maker,'sell','.1',price)
        trade(107)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT COUNT(*),COUNT(DISTINCT band) FROM trailing_terms WHERE active=1').fetchone()==(OWNERS*PER_OWNER,1)
        def inspect(who):
            result=get(who,'/positions/exits?strategy=trailing&limit=20')
            assert len(result['items'])==PER_OWNER and all(r['owner']==result['owner'] and
                r['state']=='armed' and r['trailing']['extreme']=='107' and r['trailing']['stopPrice']=='104.86' for r in result['items'])
            return result['owner']
        with ThreadPoolExecutor(OWNERS) as pool: users=list(pool.map(inspect,owners))
        assert len(set(users))==OWNERS
        order(bid,'buy','19.25',104)
        start=time.perf_counter();trade('104.86');latency=(time.perf_counter()-start)*1000
        with closing(sqlite3.connect(f.db)) as db:
            rows=db.execute("""SELECT p.uid,p.state,p.observed_seq,p.observed_price,COALESCE(o.quantity-o.remaining,0)
                FROM exit_plans p LEFT JOIN orders o ON p.order_id=o.id ORDER BY p.seq""").fetchall()
            fills=[r[-1] for r in rows]
            assert fills==[UNIT//10]*192+[UNIT//20]+[0]*191
            assert [r[1] for r in rows]==['triggered']*193+['expired']*191
            assert len({r[2] for r in rows})==1 and all(r[2] and r[3]==10486000000 for r in rows)
            assert db.execute('SELECT count(*) FROM trailing_bands').fetchone()==(0,)
            for uid in users:
                sold=sum(r[-1] for r in rows if r[0]==uid)
                locked=PER_OWNER*2*UNIT-20*sold
                expected=((100-PER_OWNER*2)*UNIT+24*sold,locked)
                actual=db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='futures' AND asset='USDT'",(uid,)).fetchone()
                assert actual==expected,(uid,expected,actual)
            assert not db.execute('PRAGMA foreign_key_check').fetchone()
        case.tearDown()
        print(json.dumps(dict(verified_traders=OWNERS,distinct_devices=OWNERS,positions=OWNERS*PER_OWNER,
              opening_order=stats(times),filled=192,partial=1,without_liquidity=191,closed_SOL='19.25',
              trigger_pair_to_final_ack_ms=round(latency,2),wallet_mismatches=0)))

if __name__=='__main__':main()
