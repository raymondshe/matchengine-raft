"""Durable TronGrid coverage across restarts, ambiguous pagination and late indexing."""
from contextlib import closing
from decimal import Decimal
import sqlite3
import time
import unittest

from fixture import Instance
import test_platform


class TronIndex(unittest.TestCase):
    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.case = test_platform.PlatformCase()
        self.case.f = self.f
        self.user, uid, _ = self.case.user('tron-index')
        self.raw = uid.replace('-', '').ljust(40, '8')
        self.address = self.f.allocate(self.user, 'TRC20', self.raw)
        self.f.stop()
        self.assigned = int(time.time()) - 1800
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("UPDATE addresses SET assigned=? WHERE address=?", (self.assigned, self.address))
        self.calls = []

    def transfer(self, qty, when):
        txid = self.f.transfer_event('TRC20', self.raw, qty, tron_time_ms=when)
        return dict(type='Transfer', to=self.address, transaction_id=txid)

    def serve(self, fn):
        def callback(addr, q):
            assert addr == self.address and q['limit'] == '200' and q['order_by'] == 'block_timestamp,asc'
            assert q['only_confirmed'] == q['only_to'] == 'true'
            params = (int(q['min_timestamp']), int(q['max_timestamp']), q.get('fingerprint', ''))
            self.calls.append(params)
            return fn(*params)
        self.f.tron_index_reply = callback
        self.f.start()

    def read(self, sql):
        with closing(sqlite3.connect(self.f.db)) as db:
            return db.execute(sql,(self.address,)).fetchone()

    def test_page_commits_before_outage_and_resumes_exact_window_after_restart(self):
        when = (self.assigned + 55) * 1000
        one, two = self.transfer('1.123456', when), self.transfer('2.123456', when)
        next_url = 'https://different.example/never-follow?fingerprint=next%2Bpage'
        def outage(a,b,fp):
            if not fp:
                return 200, dict(success=True,data=[one,one],meta={'links':{'next':next_url}})
            return 503, {}
        self.serve(outage)
        self.case.wait_for(lambda: len(self.calls)>=2 and self.case.wallet(self.user)==Decimal('1.123456'))
        admin = self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        status = self.f.api('/staff/overview',admin)['tronDepositScan']
        self.assertEqual((status['source'],status['addresses'],status['checkedAddresses'],status['pendingPages']),('trongrid',1,0,1))
        self.assertIsNone(status['checkedThroughMs'])
        old = self.read("SELECT start_ms,end_ms,fingerprint FROM tron_index_progress WHERE address=?")
        self.assertEqual(old, self.calls[-1])
        self.assertEqual(old[2], 'next+page')
        self.assertIsNone(self.read("SELECT value FROM cursors WHERE network='TRC20' AND address=?"))
        self.f.stop()
        self.calls.clear()
        self.serve(lambda a,b,fp:(200,dict(success=True,data=[one,two],meta={})))
        self.case.wait_for(lambda:self.read("SELECT value FROM cursors WHERE network='TRC20' AND address=?"))
        self.assertEqual(self.calls[0], old)
        status=self.f.api('/staff/overview',admin)['tronDepositScan']
        self.assertEqual((status['checkedAddresses'],status['pendingPages']), (1,0))
        self.assertGreaterEqual(status['checkedThroughMs'], old[1])
        last_height = self.f.tron[two['transaction_id']]['blockNumber']
        self.assertEqual(status['lastReceiptHeight'], last_height)
        self.assertEqual(status['lastVerifiedBlock'], last_height)
        self.assertEqual(self.case.wallet(self.user), Decimal('3.246912'))
        self.assertEqual(self.f.verify(self.user,'TRC20',one['transaction_id'])['new'],0)
        history=self.f.api('/deposits/history?asset=USDT&network=TRC20',self.user)
        self.assertEqual({x['txid'] for x in history['items']},{one['transaction_id'],two['transaction_id']})
        self.assertIsNone(self.read("SELECT digest FROM tron_index_fingerprints WHERE address=?"))

    def test_expired_cursor_and_full_single_millisecond_wait_for_a_complete_page(self):
        checkpoint = self.assigned * 1000
        instant = checkpoint + 10000
        one, two = self.transfer('1.000001',instant), self.transfer('2.000002',instant)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("INSERT INTO tron_index_progress(address,checkpoint,start_ms,end_ms,target_ms,fingerprint) VALUES(?,?,?,?,?,?)",
                       (self.address,checkpoint,instant,instant,instant,'expired'))
        def incomplete(start,end,fp):
            if fp == 'expired':
                return 400, dict(error='expired fingerprint')
            return 200,dict(success=True,data=[one]*200,meta={})
        self.serve(incomplete)
        self.case.wait_for(lambda:len(self.calls)>=2 and self.case.wallet(self.user)==Decimal('1.000001'))
        self.assertEqual(self.calls[:2],[(instant,instant,'expired'),(instant,instant,'')])
        self.assertEqual(self.read("SELECT checkpoint,fingerprint FROM tron_index_progress WHERE address=?"),(checkpoint,''))
        self.assertIsNone(self.read("SELECT value FROM cursors WHERE network='TRC20' AND address=?"))
        self.f.stop()
        self.serve(lambda start,end,fp:(200,dict(success=True,data=[one,two] if start<=instant<=end else [],meta={})))
        self.case.wait_for(lambda:self.read("SELECT value FROM cursors WHERE network='TRC20' AND address=?"))
        self.assertEqual(self.case.wallet(self.user),Decimal('3.000003'))
        self.assertEqual(self.f.verify(self.user,'TRC20',two['transaction_id'])['new'],0)

    def test_cycle_and_unusable_next_link_rescan_full_overlap_before_advancing(self):
        base = (self.assigned + 600) * 1000
        before, after = base-295000, base+50000
        one, two = self.transfer('1.5',before), self.transfer('2.75',after)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("INSERT INTO cursors VALUES('TRC20',?,?)",(self.address,base))
        first = []
        def paged(start,end,fp):
            if not first:
                first.extend([start,end])
            if (start,end)==tuple(first):
                step = {'':'a','a':'b','b':'a'}[fp]
                return 200,dict(success=True,data=[],meta={'links':{'next':'https://elsewhere.example/?fingerprint='+step}})
            if start==first[0] and end-start>(first[1]-first[0])//3:
                return 200,dict(success=True,data=[],meta={'links':{'next':True}})
            rows=[row for when,row in [(before,one),(after,two)] if start<=when<=end]
            return 200,dict(success=True,data=rows,meta={})
        self.serve(paged)
        def finished():
            p=self.read("SELECT value FROM cursors WHERE network='TRC20' AND address=?")
            return first and p and p[0]>=first[1]
        self.case.wait_for(finished)
        self.assertEqual(self.case.wallet(self.user), Decimal('4.25'))
        self.assertEqual([p[2] for p in self.calls[:3]],['','a','b'])
        self.assertTrue(any(p[0] == first[0] and p[1] < first[1] for p in self.calls))
        self.assertIsNone(self.read("SELECT checkpoint FROM tron_index_progress WHERE address=?"))


if __name__ == '__main__':
    unittest.main()
