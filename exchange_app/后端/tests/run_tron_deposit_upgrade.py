"""Upgrade an actual earlier signed ledger with hashless, incomplete and disputed TRC20 history."""
import argparse
from contextlib import closing
from copy import deepcopy
import json
from pathlib import Path
import socket
import sqlite3
import subprocess

import fixture
from test_platform import PlatformCase


def run(previous, current):
    original = fixture.BIN
    try:
        fixture.BIN = previous
        with fixture.Instance() as f:
            case = PlatformCase()
            case.f = f
            admin = f.api('/login',data=f.staff['平台管理员'])['token']
            a, _, _ = case.user('old-token-funding')
            b, _, _ = case.user('old-token-history')
            c, _, _ = case.user('old-token-amount')
            receipts = []
            for user, amount in [(a,11),(b,12),(c,13)]:
                raw, txid = case.credit(user, amount, net='TRC20')
                h = f.tron[txid]['blockNumber']
                receipts.append((txid,h,deepcopy(f.tron_blocks[h])))
            old_wallets = [case.me(user)['wallets'] for user in (a,b,c)]
            with socket.socket() as sock:
                sock.bind(('127.0.0.1',0))
                other = {**f.env,'EXCHANGE_BIND':'127.0.0.1:'+str(sock.getsockname()[1])}
            blocked = subprocess.run([current,'serve'],env=other,capture_output=True,text=True,timeout=12)
            assert blocked.returncode and '独占账本' in blocked.stderr
            f.stop()
            (good, hg, bg), (missing, hm, bm), (quantity, hq, bq) = receipts
            with closing(sqlite3.connect(f.db)) as db, db:
                assert db.execute('SELECT COUNT(*) FROM tron_token_proofs WHERE block_hash IS NULL').fetchone() == (3,)
                db.execute('DELETE FROM tron_token_proofs WHERE txid=?',(good,))
                db.execute('UPDATE tron_token_proofs SET block_hash=? WHERE txid=?',(bm['blockID'],missing))
            f.tron_blocks[hg] = {}
            f.tron_blocks[hm] = {**bm,'transactions':[]}
            old_amount = f.tron[quantity]['log'][0]['data']
            f.tron[quantity]['log'][0]['data'] = f'{999000000:064x}'
            fixture.BIN = current
            f.start()
            def status():
                return f.api('/staff/overview',admin)['tronDepositScan']
            def facts(user,txid):
                return f.api('/tickets/receipt',user,{'type':'deposit','network':'TRC20','id':txid,'index':0})['current']
            case.wait_for(lambda:status()['conflictingReceipts']==2,30)
            assert status()['pendingReceipts']==3 and status()['affectedAccounts']==2
            review_route='/staff/deposits/tron-review?state='
            assert {i['txid'] for i in f.api(review_route+'review',admin)['items']}=={missing,quantity}
            assert {i['txid'] for i in f.api(review_route+'pending',admin)['items']}=={good}
            assert facts(a,good)['solidStatus']=='pending' and facts(a,good)['blockHash'] is None
            assert facts(b,missing)['solidStatus']=='review' and facts(c,quantity)['solidStatus']=='review'
            assert not case.me(a)['user']['frozen'] and case.me(b)['user']['frozen'] and case.me(c)['user']['frozen']
            assert [case.me(user)['wallets'] for user in (a,b,c)]==old_wallets
            f.cli('audit-wallets')
            # An operator's separate freeze must survive later resolution of the chain problem.
            f.cmd(admin,'user_control',target=case.me(b)['user']['id'],field='frozen',value=True,reason='独立运营复核')
            f.stop()
            with closing(sqlite3.connect(f.db)) as db, db:
                db.execute('UPDATE tron_deposit_rechecks SET retry_at=0')
            f.tron_blocks[hg] = bg
            f.tron_blocks[hm] = bm
            f.start()
            case.wait_for(lambda:status()['pendingReceipts']==1)
            assert status()['conflictingReceipts']==1 and status()['affectedAccounts']==1
            assert facts(a,good)['blockHash']==bg['blockID'] and facts(b,missing)['solidStatus']=='verified'
            assert case.me(b)['user']['frozen'] and case.me(c)['user']['frozen']
            f.stop()
            with closing(sqlite3.connect(f.db)) as db, db:
                db.execute('UPDATE tron_deposit_rechecks SET retry_at=0')
            f.tron[quantity]['log'][0]['data'] = old_amount
            f.start()
            case.wait_for(lambda:status()['pendingReceipts']==0 and not case.me(c)['user']['frozen'])
            for user, (txid, height, block) in zip((a,b,c),receipts):
                assert facts(user,txid)['blockHash']==block['blockID'] and facts(user,txid)['solidStatus']=='verified'
            incidents=f.api(review_route+'history&limit=1',admin)
            following=f.api(review_route+'history&limit=1&after='+incidents['next'],admin)
            all_incidents=incidents['items']+following['items']
            assert {i['txid'] for i in all_incidents}=={missing,quantity} and all(i['closed'] and i['reason'] for i in all_incidents)
            assert [case.me(user)['wallets'] for user in (a,b,c)]==old_wallets
            assert f.verify(a,'TRC20',good)['new']==0
            backup = f.path/'copy.sqlite3'
            with closing(sqlite3.connect(f.db)) as db, closing(sqlite3.connect(backup)) as dest:
                db.backup(dest)
            for mode in ['serve-lan','serve']:
                result=subprocess.run([previous,mode],env={**other,'EXCHANGE_DB':str(backup)},capture_output=True,text=True,timeout=10)
                assert result.returncode and '账本' in result.stderr
            report=json.loads(subprocess.check_output([current,'audit-wallets'],env={**other,'EXCHANGE_DB':str(backup)}))
            assert report['mismatches']==0 and report['tronDeposits']=={'verifiedBlocks':3,'pendingTransactions':0,'conflictingTransactions':0}
            print('Three funded legacy deposits reverified without a new credit. Two independently disputed receipts and a temporarily unavailable block survived restart. Old writers fenced; manual freeze preserved.')
    finally:
        fixture.BIN = original


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('previous',type=Path)
    p.add_argument('current',type=Path)
    args=p.parse_args()
    run(args.previous.resolve(),args.current.resolve())
