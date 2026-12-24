"""Finalized Ether, shared-address USDT and customer-visible receipts."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import base64
import sqlite3
import time
import unittest

from fixture import Instance
import test_platform


class EthereumDeposits(unittest.TestCase):
    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.case = test_platform.PlatformCase()
        self.case.f = self.f
        self.buyer, self.uid, _ = self.case.user('eth-buyer')
        self.other, self.oid, _ = self.case.user('eth-peer')
        self.admin = self.f.api('/login', data=self.f.staff['平台管理员'])['token']
        self.raw = self.uid.replace('-', '').ljust(40, '1')
        self.f.allocate(self.buyer,'ERC20',self.raw)

    def history(self, asset='ETH', network='ERC20', token=None, **q):
        suffix=''.join('&'+k+'='+str(v) for k,v in q.items())
        return self.f.api('/deposits/history?network='+network+'&asset='+asset+suffix,token or self.buyer)

    def verify(self, tx, asset, want=200):
        return self.f.api('/deposits/verify',self.buyer,dict(network='ERC20',asset=asset,txid=tx),want=want)

    def receipt(self, tx, index=-1, token=None, want=200):
        return self.f.api('/tickets/receipt',token or self.buyer,dict(type='deposit',id=tx,network='ERC20',index=index),want=want)

    def admin_audit(self):
        self.assertEqual(self.f.api('/staff/ledger/audit',self.admin)['mismatches'],0)

    def test_finality_wei_carry_history_transfer_and_same_address_tokens(self):
        f=self.f
        f.eth_finalized=f.tip
        low=f.transfer_event('ERC20',self.raw,'0.000000009999999999',native=True,auto=True)
        self.verify(low,'ETH',422)
        self.assertEqual(self.history()['items'],[])
        whole=f.transfer_event('ERC20',self.raw,'0.125000000000000001',native=True,auto=True)
        f.stop();f.eth_finalized=f.tip;f.start()
        self.case.wait_for(lambda:len(self.history()['items'])==2)
        older=self.history(limit=1)
        self.assertEqual(older['items'][0]['txid'],whole)
        dust=self.history(limit=1,before=older['next'])['items'][0]
        self.assertEqual((dust['txid'],dust['amount'],dust['remainder']),(low,'0','0.000000009999999999'))
        self.assertEqual((older['items'][0]['native'],older['items'][0]['amount'],older['items'][0]['remainder']),('0.125000000000000001','0.12500001','0'))
        self.assertEqual(self.case.wallet(self.buyer,asset='ETH'), Decimal('.12500001'))
        self.assertEqual(self.verify(whole,'ETH')['new'],0)
        self.verify(whole,'USDT',422)
        self.case.move(self.buyer,'spot','.12500001','ETH')
        self.assertEqual(self.case.wallet(self.buyer,'spot','ETH'),Decimal('.12500001'))
        self.assertEqual(self.case.wallet(self.buyer,asset='ETH'),0)
        self.assertEqual(self.receipt(low)['current']['state'],'remainder')
        self.receipt(whole,token=self.other,want=422)
        self.assertFalse(self.history(token=self.other)['items'])
        del f.eth_finalized
        usdt=f.transfer_event('ERC20',self.raw,'25.123456',auto=True)
        self.verify(usdt,'ETH',422)
        self.verify(usdt,'USDT')
        entry=self.history('USDT')['items'][0]
        self.assertEqual((entry['txid'],entry['native'],entry['amount'],entry['index']),(usdt,'25.123456','25.123456',3))
        self.assertEqual(entry['blockHash'],f.eth[usdt]['receipt']['blockHash'])
        self.assertEqual(self.history()['items'][0]['txid'],whole)
        _,tron=self.case.credit(self.buyer,'12.34',net='TRC20')
        self.assertEqual(self.history('USDT','TRC20')['items'][0]['txid'],tron)
        self.f.api('/deposits/history?network=TRC20&asset=ETH',self.buyer,want=422)
        self.f.api('/deposits/history?network=ERC20&asset=USDT&limit=101',self.buyer,want=422)
        self.admin_audit()

    def test_public_address_code_is_bound_to_its_owner_network_and_asset(self):
        f=self.f
        def qr(asset, token=None, **extra):
            return f.api('/deposits/address-qr?network=ERC20&asset='+asset,token or self.buyer,**extra)
        for asset in ['ETH','USDT']:
            code=qr(asset)
            self.assertEqual((code['owner'],code['asset'],code['network'],code['address']),
                (self.uid,asset,'ERC20','0x'+self.raw))
            self.assertEqual(code['mime'],'image/png')
            self.assertTrue(base64.b64decode(code['base64'],validate=True).startswith(b'\x89PNG\r\n\x1a\n'))
        qr('ETH',self.other,want=422)
        qr('BTC',want=422)
        f.api('/deposits/address-qr?network=ERC20&asset=ETH&address=unused',self.buyer,want=422)
        f.api('/deposits/address-qr?network=ERC20&asset=ETH',want=401)

    def test_scan_skips_reverts_and_custody_only_and_manual_replay_is_idempotent(self):
        fail=self.f.transfer_event('ERC20',self.raw,'1.2345',native=True,auto=True,success=False)
        internal=self.f.transfer_event('ERC20',self.raw,'2.3456',native=True,auto=True)
        for key in ['transaction','receipt']:
            self.f.eth[internal][key]['from']='0x'+self.raw
        good=self.f.transfer_event('ERC20',self.raw,'0.502',native=True,auto=True)
        with ThreadPoolExecutor(max_workers=8) as pool:
            results=list(pool.map(lambda _:self.verify(good,'ETH'),range(8)))
        self.assertLessEqual(sum(r['new'] for r in results),1)
        self.case.wait_for(lambda:any(r['network']=='ERC20' and r['lastBlock']==self.f.tip for r in self.f.api('/staff/overview',self.admin)['nativeNetworks']))
        self.assertEqual([r['txid'] for r in self.history()['items']],[good])
        self.verify(internal,'ETH',422);self.verify(fail,'ETH',422)
        self.assertEqual(self.case.wallet(self.buyer,asset='ETH'),Decimal('.502'))
        self.admin_audit()

    def test_legacy_manual_principal_rescanned_only_wei_delta_is_new_money(self):
        f=self.f
        f.stop()
        f.times[100]=int(time.time())-10
        old1=f.transfer_event('ERC20',self.raw,'0.100000000000000001',native=True,auto=True)
        old2=f.transfer_event('ERC20',self.raw,'0.100000009999999999',native=True,auto=True)
        with closing(sqlite3.connect(f.db)) as db:
            db.execute("DELETE FROM native_deposit_addresses WHERE network='ERC20'")
            db.execute("DELETE FROM eth_address_backfill")
            for i,tx in enumerate((old1,old2)):
                h=int(f.eth[tx]['receipt']['blockNumber'],16)
                db.execute('INSERT INTO deposits(network,txid,idx,uid,address,asset,amount,height,created) VALUES(?,?,-1,?,?,?,?,?,?)',
                    ('ERC20',tx,self.uid,'0x'+self.raw,'ETH',10000000,h,f.times[h]))
                db.execute("INSERT INTO movements(ref,uid,wallet,asset,free_delta,held_delta,free_after,held_after,reason,created) VALUES(?,?,'funding','ETH',10000000,0,?,0,'链上充值确认',?)",('ERC20:'+tx+':-1',self.uid,(i+1)*10000000,f.times[h]))
            db.execute("INSERT INTO wallets(uid,wallet,asset,free,held) VALUES(?,'funding','ETH',20000000,0) ON CONFLICT(uid,wallet,asset) DO UPDATE SET free=excluded.free",(self.uid,))
            db.execute("INSERT OR REPLACE INTO cursors VALUES('ERC20',?,?)",('0x'+self.raw,f.tip+500))
            db.commit()
        f.start()
        self.case.wait_for(lambda:self.case.wallet(self.buyer,asset='ETH')==Decimal('.20000001'))
        self.assertEqual(self.history()['items'][0]['carried'],'0.00000001')
        f.stop();f.start()
        self.assertEqual(self.verify(old1,'ETH')['new'],0)
        self.assertEqual(self.verify(old2,'ETH')['new'],0)
        with closing(sqlite3.connect(f.db)) as db:
            self.assertEqual(db.execute("SELECT count(*),sum(amount) FROM deposits WHERE asset='ETH'").fetchone(),(2,20000000))
            self.assertEqual(db.execute("SELECT count(*),sum(free_delta) FROM movements WHERE reason='ETH 历史尾数结转'").fetchone(),(1,1))
        self.admin_audit()

    def test_finalized_fork_freezes_affected_token_and_native_accounts_then_recovers(self):
        f=self.f
        native=f.transfer_event('ERC20',self.raw,'0.15',native=True)
        self.verify(native,'ETH')
        self.case.move(self.buyer,'spot','.15','ETH')
        other_raw,token=self.case.credit(self.other,26)
        first=int(f.eth[native]['receipt']['blockNumber'],16)
        second=int(f.eth[token]['receipt']['blockNumber'],16)
        f.eth_hashes={h:'0x'+format(h+50000,'064x') for h in [first,second]}
        self.case.wait_for(lambda:self.case.me(self.buyer)['user']['frozen'] and self.case.me(self.other)['user']['frozen'])
        self.assertEqual(self.case.me(self.buyer)['networkHolds']['ERC20'],first)
        self.assertEqual(self.case.wallet(self.buyer,'spot','ETH'),Decimal('.15'))
        f.eth_hashes.clear()
        self.case.wait_for(lambda:not self.case.me(self.buyer)['user']['frozen'] and not self.case.me(self.other)['user']['frozen'])
        self.assertEqual(self.f.verify(self.other,'ERC20',token)['new'],0)
        self.assertEqual(self.verify(native,'ETH')['new'],0)
        self.admin_audit()
