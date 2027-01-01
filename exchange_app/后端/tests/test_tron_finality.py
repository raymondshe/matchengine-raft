"""Reconcile confirmed TRC20 transactions with their solid blocks and the funding ledger."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from decimal import Decimal
import json
import sqlite3
import subprocess

from fixture import BIN, Instance
from test_c2c_incoming import second_service
from test_platform import PlatformCase


class SolidDeposits(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.who, self.uid, _ = self.user('solid-owner')
        self.raw = self.uid.replace('-', '').ljust(40, '2')
        self.address = self.f.allocate(self.who, 'TRC20', self.raw)
        self.admin = self.f.api('/login',data=self.f.staff['平台管理员'])['token']

    def history(self):
        return self.f.api('/deposits/history?network=TRC20&asset=USDT', self.who)['items']

    def receive(self, quantity):
        txid = self.f.transfer_event('TRC20', self.raw, quantity)
        height = self.f.tron[txid]['blockNumber']
        return txid, height, self.f.tron_blocks[height]

    def test_solid_membership_receipt_and_execution_agree_before_any_credit(self):
        f = self.f
        txid, height, block = self.receive('12.345678')
        original = deepcopy(block)
        for change in (
            {'transactions': []},
            {'blockID': 'f'*64},
            {'transactions': [{**original['transactions'][0], 'raw_data_hex': '00'}]},
            {'transactions': original['transactions'] * 2},
            {'block_header': {'raw_data': {'number': height, 'timestamp': original['block_header']['raw_data']['timestamp']+1}}},
        ):
            f.tron_blocks[height] = {**original, **change}
            f.verify(self.who, 'TRC20', txid, 422)
        f.tron_blocks[height] = original
        f.tron[txid]['receipt']['result'] = 'REVERT'
        f.verify(self.who, 'TRC20', txid, 422)
        self.assertEqual(self.wallet(self.who), 0)
        self.assertEqual(self.history(), [])
        f.tron[txid]['receipt']['result'] = 'SUCCESS'
        with second_service(f) as peer, ThreadPoolExecutor(8) as pool:
            counts = list(pool.map(lambda i: (f,peer)[i%2].verify(self.who,'TRC20',txid)['new'], range(8)))
        self.assertEqual(sum(counts), 1)
        row, = self.history()
        self.assertEqual((row['solidStatus'],row['blockHash'],row['blockTime'],row['amount']),
                         ('verified',original['blockID'],f.tron[txid]['blockTimeStamp']//1000,'12.345678'))
        facts = f.api('/tickets/receipt',self.who,{'type':'deposit','network':'TRC20','id':txid,'index':row['index']})['current']
        self.assertEqual((facts['solidStatus'],facts['blockHash']),('verified',original['blockID']))
        self.assertEqual(self.wallet(self.who),Decimal('12.345678'))
        status = f.api('/staff/overview',self.admin)['tronDepositScan']
        self.assertEqual((status['pendingReceipts'],status['conflictingReceipts'],status['lastVerifiedBlock']),(0,0,height))
        with closing(sqlite3.connect(f.db)) as db:
            self.assertEqual(db.execute('SELECT verified_address,verified_amount FROM tron_token_proofs WHERE txid=?',(txid,)).fetchone(),(self.address,1234567800))
        f.cli('audit-wallets')

    def test_finalized_history_conflict_protects_proceeds_and_recovers_only_the_chain_hold(self):
        f=self.f
        one,h1,b1=self.receive('11')
        f.verify(self.who,'TRC20',one)
        self.move(self.who,'spot',5)
        other,oid,_=self.user('another-receiver')
        raw=oid.replace('-','').ljust(40,'2')
        f.allocate(other,'TRC20',raw)
        two=f.transfer_event('TRC20',raw,'13')
        f.verify(other,'TRC20',two)
        untouched,_,_=self.user('unaffected')
        self.credit(untouched,25)
        h2=f.tron[two]['blockNumber']
        saved={h:f.tron_blocks[h]['blockID'] for h in (h1,h2)}
        for h in saved:
            f.tron_blocks[h]['blockID']=f'{h:016x}'+'d'*48
        self.wait_for(lambda: self.me(self.who)['networkHolds'].get('TRC20')==h1 and self.me(other)['user']['frozen'],25)
        self.assertTrue(self.me(self.who)['user']['frozen'])
        self.assertEqual(self.history()[0]['solidStatus'],'review')
        list_path='/staff/deposits/tron-review'
        f.api(list_path,self.who,want=403)
        support=f.api('/login',data=f.staff['客服坐席'])['token']
        f.api(list_path,support,want=403)
        first=f.api(list_path+'?state=review&limit=1',self.admin)
        second=f.api(list_path+'?state=review&limit=1&after='+first['next'],self.admin)
        self.assertEqual({r['txid'] for r in first['items']+second['items']},{one,two})
        self.assertIsNone(second['next'])
        f.api(list_path+'?state=pending&after='+first['next'],self.admin,want=422)
        self.assertEqual(f.api(list_path+'?state=history',self.admin)['items'][0]['closed'],None)
        self.assertFalse(self.me(untouched)['user']['frozen'])
        self.move(untouched,'spot',1)
        later,_,_=self.receive('7')
        f.verify(self.who,'TRC20',later,want=(403,422,503))
        f.cmd(self.admin,'user_control',target=oid,field='frozen',value=True,reason='人工核对')
        self.assertEqual(self.wallet(self.who,'spot'),5)
        # Restoring the earlier header alone cannot clear the later divergence.
        f.tron_blocks[h1]['blockID']=saved[h1]
        f.stop();f.start()
        self.assertTrue(self.me(self.who)['user']['frozen'])
        self.assertEqual(self.wallet(other),13)
        f.tron_blocks[h2]['blockID']=saved[h2]
        self.wait_for(lambda: not self.me(self.who)['user']['frozen'],25)
        self.assertTrue(self.me(other)['user']['frozen'])
        self.assertNotIn('TRC20',self.me(self.who)['networkHolds'])
        self.assertEqual(f.verify(self.who,'TRC20',one)['new'],0)
        self.assertEqual(f.verify(self.who,'TRC20',later)['new'],1)
        self.assertEqual(self.wallet(self.who),13)
        self.assertEqual(f.api(list_path+'?state=review',self.admin)['items'],[])
        journal=f.api(list_path+'?state=history',self.admin)['items']
        self.assertTrue(journal and all(row['closed']>=row['opened'] for row in journal))
        f.cli('audit-wallets')

    def test_audit_detects_missing_canonical_evidence_in_a_restored_copy(self):
        f=self.f
        txid,h,_=self.receive('3')
        f.verify(self.who,'TRC20',txid)
        copy=f.path/'audit-copy.sqlite3'
        with closing(sqlite3.connect(f.db)) as src, closing(sqlite3.connect(copy)) as dst:
            src.backup(dst)
            with dst:
                dst.execute('DELETE FROM tron_credited_blocks WHERE height=?',(h,))
        result=subprocess.run([BIN,'audit-wallets'],env={**f.env,'EXCHANGE_DB':str(copy)},capture_output=True,text=True)
        self.assertNotEqual(result.returncode,0)
        report=json.loads(result.stdout)
        self.assertGreater(report['mismatches'],0)
        self.assertEqual(report['issues'][0]['reference'],txid)
        f.cli('audit-wallets')

    def test_repeated_lookup_reopens_a_verified_receipt_when_the_solid_node_disagrees(self):
        f=self.f
        txid,_,block=self.receive('3.02')
        f.verify(self.who,'TRC20',txid)
        saved=deepcopy(block['transactions'])
        block['transactions']=[]
        f.verify(self.who,'TRC20',txid,want=503)
        self.assertTrue(self.me(self.who)['user']['frozen'])
        self.assertEqual(self.history()[0]['solidStatus'],'review')
        self.assertEqual(self.wallet(self.who),Decimal('3.02'))
        self.assertEqual(f.api('/staff/deposits/tron-review?state=review',self.admin)['items'][0]['txid'],txid)
        block['transactions']=saved
        with closing(sqlite3.connect(f.db)) as db, db:
            db.execute('UPDATE tron_deposit_rechecks SET retry_at=0 WHERE txid=?',(txid,))
        self.wait_for(lambda:not self.me(self.who)['user']['frozen'],20)
        self.assertEqual(f.verify(self.who,'TRC20',txid)['new'],0)
        self.assertEqual(self.history()[0]['solidStatus'],'verified')
