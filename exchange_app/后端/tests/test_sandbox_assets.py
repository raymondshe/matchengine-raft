"""Test-only inventory is independent of cash grants, deposits and main-ledger credentials."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
import sqlite3
import uuid

from test_platform import PlatformCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from run_ledger_recovery import keys,handoff
from test_margin_exit import terms,body

KIND='sandbox_trade_assets'
BUNDLE={'BTC':'0.01','ETH':'0.5','BNB':'2','SOL':'10'}


class PlatformBlock(PlatformCase):
    def test_platform_has_no_test_asset_table_or_credit_command(self):
        who,_,_=self.user('normal-ledger')
        for t in (who,self.admin,self.support):
            self.f.cmd(t,KIND,want=422)
        self.assertIsNone(self.me(who)['sandbox'])
        self.assertIsNone(self.f.api('/staff/overview',self.admin)['sandboxAssets'])
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM sqlite_schema WHERE name='sandbox_trade_grants'").fetchone()[0],0)
        self.f.cli('audit-wallets')


class AssetLab(PlatformCase):
    sandbox=True
    setUpClass=classmethod(lambda cls:None)

    def setUp(self):
        from fixture import Instance
        self.f=Instance(sandbox=True).__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.admin=self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        self.support=self.f.api('/login',data=self.f.staff['客服坐席'])['token']
        self.owner,self.uid,_=self.user('test-assets')

    def test_exact_bundle_two_processes_permissions_freeze_and_rollback(self):
        f=self.f
        self.assertFalse(self.me(self.owner)['sandbox']['trading']['claimed'])
        f.cmd(self.support,KIND,want=403)
        for fields in [dict(asset='USDT'),dict(quantity='2'),dict(target=self.uid)]:
            f.cmd(self.admin,KIND,**fields,want=422)
        f.cmd(self.admin,'user_control',field='frozen',target=self.uid,value=True,reason='冻结测试')
        f.cmd(self.owner,KIND,want=403)
        f.cmd(self.admin,'user_control',field='frozen',target=self.uid,value=False,reason='解除冻结')
        with closing(sqlite3.connect(f.db)) as db,db:
            db.execute("""CREATE TRIGGER interrupt_grant BEFORE INSERT ON movements WHEN NEW.asset='SOL'
                         AND NEW.reason='领取隔离联调交易币' BEGIN SELECT RAISE(ABORT,'simulate interrupted grant'); END""")
        nonce=uuid.uuid4().hex
        f.cmd(self.owner,KIND,nonce=nonce,want=500)
        with closing(sqlite3.connect(f.db)) as db,db:
            self.assertEqual(db.execute('SELECT count(*) FROM sandbox_trade_grants').fetchone(),(0,))
            self.assertEqual(db.execute("SELECT count(*) FROM movements WHERE reason='领取隔离联调交易币'").fetchone(),(0,))
            db.execute('DROP TRIGGER interrupt_grant')
        with second_service(f) as peer, ThreadPoolExecutor(8) as pool:
            receipts=list(pool.map(lambda i:(f if i%2==0 else peer).cmd(self.owner,KIND,nonce=nonce if i<4 else None),range(8)))
        r=receipts[0]
        self.assertTrue(all(x==r for x in receipts))
        self.assertEqual({x['asset']:x['amount'] for x in r['assets']},BUNDLE)
        self.assertEqual(self.me(self.owner)['sandbox']['trading'],r)
        self.assertFalse(self.me(self.owner)['sandbox']['claimed'])
        self.assertEqual(self.wallet(self.owner),0)
        for asset,amount in BUNDLE.items():
            self.assertEqual(self.wallet(self.owner,asset=asset),D(amount))
        other=f.cmd(self.admin,KIND)
        self.assertNotEqual(other['id'],r['id'])
        self.assertEqual(f.api('/staff/overview',self.admin)['sandboxAssets'],other)
        result=f.api('/staff/ledger/audit',self.admin)
        self.assertEqual((result['sandboxAssetClaims'],result['mismatches']),(2,0))
        self.assertTrue(all(x['deposits']=='0' and D(x['sandboxGrants'])==2*D(BUNDLE[x['asset']]) for x in result['assets']))
        f.stop()
        f.start()
        self.assertEqual(f.cmd(self.owner,KIND),r)
        f.cli('audit-wallets')
        for i,statement in enumerate([
            "UPDATE sandbox_trade_grants SET nonce='wrong'",
            "UPDATE movements SET ref='wrong' WHERE asset='SOL' AND reason='领取隔离联调交易币'",
            "DROP TABLE sandbox_trade_grants"
        ]):
            copy=f.path/f'bad-bundle-{i}.sqlite3'
            with closing(sqlite3.connect(f.db)) as src,closing(sqlite3.connect(copy)) as db,db:
                src.backup(db)
                db.execute('DROP TRIGGER sandbox_trade_lock')
                db.execute(statement)
            command(f,'audit-wallets',db=copy,ok=False)

    def test_sandbox_loan_short_buyback_and_sweep_survive_signed_handoff(self):
        f=self.f
        book,_,_=self.user('sandbox-peer')
        f.cmd(self.admin,KIND)
        f.cmd(self.admin,'fund_pool',asset='SOL',quantity='2')
        f.cmd(self.owner,'sandbox_fund')
        self.move(self.owner,'margin:SOL',100)
        f.cmd(self.owner,'borrow',symbol='SOL',asset='SOL',quantity='0.5')
        f.cmd(book,'sandbox_fund')
        r=f.cmd(book,KIND)
        self.move(book,'spot',100)
        self.move(book,'spot',1,'SOL')
        self.order(book,'buy','.5',100,sym='SOL')
        self.order(self.owner,'sell','.5',100,sym='SOL',wallet='margin:SOL')
        self.order(book,'sell','1',99,sym='SOL')
        q=f.api('/margin/exits/preview',self.owner,terms(symbol='SOL',mode='close',settle='USDT',sweep=True,bandBps=300))
        exit_key=uuid.uuid4().hex
        report=f.api('/command',self.owner,body(q),exit_key)
        self.assertEqual(report['trade']['side'],'buy')
        self.assertEqual(self.wallet(self.owner,'margin:SOL'),0)
        self.assertEqual(self.wallet(self.owner,'margin:SOL','SOL'),0)
        self.assertGreater(self.wallet(self.owner,'spot'),100)
        self.assertEqual(self.me(self.owner)['marginAccounts']['SOL']['assets']['SOL']['owed'],'0')
        authority=keys(f)
        f.stop()
        handoff(f,*authority)
        self.assertEqual(f.api('/command',self.owner,body(q),exit_key),report)
        self.assertEqual(f.cmd(book,KIND),r)
        self.assertEqual(f.api('/staff/ledger/audit',self.admin)['sandboxAssetClaims'],2)
        f.cli('audit-wallets')
        f.cli('audit-isolated-margin')
        f.cli('audit-spot-settlements')
