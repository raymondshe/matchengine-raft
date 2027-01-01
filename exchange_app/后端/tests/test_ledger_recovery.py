"""Exercise authenticated online ledger archives, read-only recovery and transfer of write ownership."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path
import json
import shutil
import socket
from urllib.request import urlopen
from urllib.error import URLError
import sqlite3
import subprocess
import uuid

from fixture import BIN, Instance
from test_platform import PlatformCase


def command(f, *args, db=None, ok=True):
    result = subprocess.run([str(BIN), *map(str, args)], env={**f.env, 'EXCHANGE_DB': str(db or f.db)},
                            capture_output=True, text=True, timeout=30)
    if (result.returncode == 0) != ok:
        raise AssertionError((args[0], result.returncode, result.stderr[-360:]))
    if not ok:
        return result.stderr
    return json.loads(result.stdout)


class LedgerRecovery(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.admin = self.f.api('/login', data=self.f.staff['平台管理员'])['token']
        self.support = self.f.api('/login', data=self.f.staff['客服坐席'])['token']
        self.token, self.owner, self.creds = self.user('ledger-owner')
        self.key = self.f.path/'private.agekey'
        self.recipient = command(self.f, 'ledger-recovery-key', self.key)['recipient']
        self.pin = command(self.f, 'ledger-backup-authority')['authority']

    def tearDown(self):
        # Tests with deliberately inconsistent or >64-bit aggregate fixtures inspect the Rust audit directly.
        pass

    def backup(self, name):
        p = self.f.path/name
        command(self.f,'backup-ledger',self.recipient,p)
        return p

    def restore(self, bundle, name):
        target = self.f.path/name
        row = command(self.f,'restore-ledger',bundle,self.pin,self.key,target)
        self.assertEqual((row['state'],row['mismatches']),('review',0))
        return target/'exchange.sqlite3', row['target']

    def test_private_journal_pages_preserve_exact_amounts_and_reference(self):
        self.credit(self.token,100)
        for _ in range(27):
            self.move(self.token,'spot',1)
            self.move(self.token,'funding',1,source='spot')
        other,other_id,_=self.user('other-journal')
        self.credit(other,31)
        path='/wallets/history?wallet=spot&asset=USDT&limit=9'
        page=self.f.api(path,self.token)
        self.assertEqual((page['owner'],page['wallet'],len(page['items'])),(self.owner,'spot',9))
        first=page['items'][0]['seq']
        self.move(self.token,'spot',2)
        seen=[]
        while True:
            self.assertTrue(all(r['wallet']=='spot' and r['asset']=='USDT' and isinstance(r['free_after'],str) for r in page['items']))
            seen.extend(int(r['seq']) for r in page['items'])
            if not page['next']:break
            page=self.f.api(path+'&before='+page['next'],self.token)
        self.assertEqual(seen,sorted(set(seen),reverse=True))
        self.assertEqual((len(seen),str(seen[0])),(54,first))
        self.f.api(path+'&owner='+other_id,self.token,want=422)
        self.f.api('/staff/ledger/history?owner='+self.owner,self.support,want=403)
        self.f.api('/staff/ledger/audit',self.token,want=403)
        self.f.api('/wallets/history',want=401)
        result=self.f.api('/staff/ledger/history?owner='+self.owner+'&limit=2',self.admin)
        self.assertTrue(all(r['ref'] for r in result['items']))
        self.assertEqual(result['items'],self.f.api('/wallets/history?limit=2',self.token)['items'])
        self.assertEqual(self.f.api('/staff/ledger/audit',self.admin)['mismatches'],0)
        self.assertEqual(command(self.f,'audit-wallets')['mismatches'],0)

    def test_wide_totals_each_journal_balance_and_independent_external_owner(self):
        _,other,_=self.user('wide-journal')
        n=6_000_000_000_000_000_001
        with closing(sqlite3.connect(self.f.db)) as db,db:
            for uid in [self.owner,other]:
                key=uuid.uuid4().hex
                db.execute("INSERT INTO deposits VALUES('ERC20',?,0,?,'local','USDT',?,1,1)",(key,uid,n))
                db.execute("INSERT INTO wallets VALUES(?,'funding','USDT',?,0)",(uid,n))
                db.execute("INSERT INTO movements(ref,uid,wallet,asset,free_delta,held_delta,free_after,held_after,reason,created) VALUES(?,?,'funding','USDT',?,0,?,0,'链上充值确认',1)",('ERC20:'+key+':0',uid,n,n))
        report=self.f.api('/staff/ledger/audit',self.admin)
        self.assertEqual((report['mismatches'],report['assets'][0]['expected']),(0,'120000000000.00000002'))
        self.assertEqual(self.f.api('/staff/overview',self.admin)['totals'][0]['free'],'120000000000.00000002')
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("UPDATE movements SET free_after=free_after-1 WHERE uid=?",(self.owner,))
            db.execute("UPDATE deposits SET uid=CASE uid WHEN ? THEN ? ELSE ? END",(self.owner,other,self.owner))
        bad=self.f.api('/staff/ledger/audit',self.admin)
        self.assertGreaterEqual(bad['mismatches'],3)
        self.assertEqual(bad['assets'][0]['difference'],'0')
        self.assertIn('逐笔余额与变动不符',{x['issue'] for x in bad['issues']})
        self.assertIn('出入金凭证与记账账户或金额不符',{x['issue'] for x in bad['issues']})
        path=self.f.path/'invalid-backup'
        command(self.f,'backup-ledger',self.recipient,path,ok=False)
        self.assertFalse(path.exists())

    def test_coherent_wallet_totals_cannot_certify_a_missing_c2c_liability(self):
        self.credit(self.token,150)
        self.f.cmd(self.token,'merchant_apply')
        self.f.cmd(self.admin,'merchant_review',target=self.owner,decision='approved',required='50',reason='联调担保')
        self.f.cmd(self.token,'merchant_pledge',quantity='50')
        ad=self.f.cmd(self.token,'ad',side='sell',quantity='50',price='7.10',minimum='1',maximum='20',method='转账',payment='联调收款')['id']
        buyer,_,_=self.user('escrow-buyer')
        order=self.f.cmd(buyer,'p2p_order',ad=ad,quantity='10')['id']
        self.assertEqual(command(self.f,'audit-wallets')['mismatches'],0)
        self.backup('with-escrow')
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("UPDATE p2p_orders SET quantity=quantity+100000000 WHERE id=?",(order,))
        # The independent seller hold now catches a changed crypto quantity.
        self.assertIn('资金总账存在差异',command(self.f,'audit-wallets',ok=False))
        dest=self.f.path/'mismatch'
        command(self.f,'backup-ledger',self.recipient,dest,ok=False)
        self.assertFalse(dest.exists())
        # A fiat-only discrepancy still needs the independent C2C domain check.
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("UPDATE p2p_orders SET quantity=quantity-100000000,fiat=fiat+1000000 WHERE id=?",(order,))
        self.assertEqual(command(self.f,'audit-wallets')['mismatches'],0)
        self.assertIn('audit-c2c',command(self.f,'backup-ledger',self.recipient,dest,ok=False))
        self.assertFalse(dest.exists())

    def test_authenticated_archive_requires_pins_receipts_keys_and_new_paths(self):
        self.credit(self.token,18)
        bundle=self.backup('hot')
        receipt=json.loads((bundle/'receipt.json').read_text())
        self.assertEqual(receipt['data']['authority'],self.pin)
        self.assertTrue((bundle/'ledger.age').read_bytes().startswith(b'age-encryption.org/v1'))
        self.assertNotIn(self.creds['email'].encode(),(bundle/'ledger.age').read_bytes())
        self.assertEqual(bundle.stat().st_mode&0o077,0)
        self.assertEqual(self.key.stat().st_mode&0o077,0)
        other=self.f.path/'wrong.key'
        command(self.f,'ledger-recovery-key',other)
        target=self.f.path/'bad'
        def rejected(b,pin=self.pin,key=self.key):
            command(self.f,'restore-ledger',b,pin,key,target,ok=False)
            self.assertFalse(target.exists())
        rejected(bundle,'00'*32)
        rejected(bundle,key=other)
        damaged=self.f.path/'damaged'
        shutil.copytree(bundle,damaged)
        data=json.loads((damaged/'receipt.json').read_text())
        data['data']['environment']='c2c-sandbox'
        (damaged/'receipt.json').write_text(json.dumps(data))
        rejected(damaged)
        shutil.copy(bundle/'receipt.json',damaged/'receipt.json')
        with (damaged/'ledger.age').open('r+b') as f:f.truncate(receipt['data']['archiveBytes']-17)
        rejected(damaged)
        already=self.f.path/'existing'
        already.mkdir();(already/'sentinel').write_text('retained')
        command(self.f,'restore-ledger',bundle,self.pin,self.key,already,ok=False)
        self.assertEqual((already/'sentinel').read_text(),'retained')
        linked=self.f.path/'link'
        linked.symlink_to(already,target_is_directory=True)
        command(self.f,'backup-ledger',self.recipient,linked,ok=False)
        original=self.key.read_bytes()
        command(self.f,'ledger-recovery-key',self.key,ok=False)
        self.assertEqual(original,self.key.read_bytes())
        commands=[str(BIN),'restore-ledger',str(bundle),self.pin,str(self.key),str(self.f.path/'race')]
        with ThreadPoolExecutor(2) as pool:
            results=list(pool.map(lambda _:subprocess.run(commands,env=self.f.env,capture_output=True).returncode, range(2)))
        self.assertEqual(sum(x==0 for x in results),1)
        recovered=self.f.path/'race'/'exchange.sqlite3'
        self.assertEqual(command(self.f,'audit-wallets',db=recovered)['mismatches'],0)
        command(self.f,'init-staff',db=recovered,ok=False)

    def test_planned_handoff_fences_source_and_allows_one_target_across_restarts(self):
        self.credit(self.token,125)
        self.move(self.token,'spot',7)
        command(self.f,'fence-ledger',ok=False)
        # Both application processes hold the shared writer gate. Fencing requires both to stop.
        with socket.socket() as sock:
            sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
        second=subprocess.Popen([str(BIN),'serve'],env={**self.f.env,'EXCHANGE_BIND':'127.0.0.1:'+str(port)},stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            def ready():
                self.assertIsNone(second.poll())
                try:
                    with urlopen('http://127.0.0.1:'+str(port)+'/api/health',timeout=1) as r:return r.status==200
                except URLError:return False
            self.wait_for(ready)
            self.f.stop();command(self.f,'fence-ledger',ok=False)
        finally:
            second.terminate();second.wait(timeout=5)
        fence=command(self.f,'fence-ledger')
        self.assertEqual(command(self.f,'fence-ledger'),fence)
        command(self.f,'init-staff',ok=False)
        final=self.backup('final')
        dst,tag=self.restore(final,'first-target')
        dst2,tag2=self.restore(final,'second-target')
        grant=command(self.f,'authorize-ledger-handoff',final/'receipt.json',tag)
        self.assertEqual(command(self.f,'authorize-ledger-handoff',final/'receipt.json',tag),grant)
        command(self.f,'authorize-ledger-handoff',final/'receipt.json',tag2,ok=False)
        pf=self.f.path/'grant.json';pf.write_text(json.dumps(grant))
        command(self.f,'activate-ledger',pf,db=dst2,ok=False)
        self.assertFalse(command(self.f,'activate-ledger',pf,db=dst)['replayed'])
        self.assertTrue(command(self.f,'activate-ledger',pf,db=dst)['replayed'])
        self.f.db=dst;self.f.env['EXCHANGE_DB']=str(dst);self.f.start()
        self.assertEqual(self.wallet(self.token,'spot'),7)
        self.move(self.token,'funding',7,source='spot')
        self.assertEqual(self.wallet(self.token),125)
        self.assertEqual(command(self.f,'audit-wallets')['mismatches'],0)

    def test_unplanned_recovery_rejects_stale_or_edited_snapshot_and_revokes_old_access(self):
        self.credit(self.token,44)
        early=self.backup('earlier')
        self.move(self.token,'spot',5)
        late=self.backup('latest')
        past,oldtag=self.restore(early,'stale')
        dst,tag=self.restore(late,'target')
        wrong,wrongtag=self.restore(late,'edited')
        def activate(path,t,receipt,ok=True):
            return command(self.f,'activate-ledger-after-loss',t,receipt,'node-isolation-42','external-settlement-48',db=path,ok=ok)
        activate(past,oldtag,late/'receipt.json',False)
        activate(dst,oldtag,late/'receipt.json',False)
        with closing(sqlite3.connect(wrong)) as db,db:
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute("UPDATE users SET nick='premature write' WHERE id=?",(self.owner,))
            # A damaged offline copy with its write guard restored must still fail the independent content digest.
            ddl=db.execute("SELECT sql FROM sqlite_schema WHERE name='ledger_write_guard_update_users'").fetchone()[0]
            db.execute("DROP TRIGGER ledger_write_guard_update_users")
            db.execute("UPDATE users SET nick='changed-after-copy' WHERE id=?",(self.owner,))
            db.execute(ddl)
        activate(wrong,wrongtag,late/'receipt.json',False)
        self.f.process.kill();self.f.process.wait(timeout=5)
        self.assertEqual(activate(dst,tag,late/'receipt.json')['method'],'disaster')
        self.assertTrue(activate(dst,tag,late/'receipt.json')['replayed'])
        self.f.db=dst;self.f.env['EXCHANGE_DB']=str(dst);self.f.start()
        self.f.api('/me',self.token,want=401)
        self.assertEqual(self.f.api('/login',data=self.creds),{'step':'verify_device'})
        proof=self.f.email_proof('device',self.creds)
        login=self.f.api('/login',data={**self.creds,**proof})['token']
        self.assertEqual(self.wallet(login,'spot'),5)
        self.assertEqual(command(self.f,'audit-wallets')['mismatches'],0)

    def test_three_sandbox_payment_rails_survive_handoff_and_reconcile_refund(self):
        from test_c2c_reviews import ReviewHelpers
        with Instance(sandbox=True) as f:
            case=ReviewHelpers();case.f=f
            case.admin=f.api('/login',data=f.staff['平台管理员'])['token']
            support=f.api('/login',data=f.staff['客服坐席'])['token']
            shop,merchant,buyer,bid,ad=case.users()
            orders={}
            for rail,amount in [('alipay','2'),('wechat','3'),('bank','4')]:
                oid=case.new(buyer,ad,amount,rail);orders[rail]=oid
                f.cmd(buyer,'sandbox_pay',id=oid)
                if rail=='alipay':f.release(shop,oid)
            f.cmd(buyer,'p2p_step',id=orders['bank'],step='dispute',reason='联调银行卡退款核验')
            expected=lambda: f.api('/staff/ledger/audit',case.admin)
            self.assertEqual(expected()['mismatches'],0)
            f.stop();command(f,'fence-ledger')
            point=f.path/'all-rails';command(f,'backup-ledger',self.recipient,point)
            dest=f.path/'secondary'
            command(f,'restore-ledger',point,self.pin,self.key,dest,ok=False)
            pin=command(f,'ledger-backup-authority')['authority']
            restored=command(f,'restore-ledger',point,pin,self.key,dest)
            self.assertEqual(restored['environment'],'c2c-sandbox')
            signed=command(f,'authorize-ledger-handoff',point/'receipt.json',restored['target'])
            permit=f.path/'grant.json';permit.write_text(json.dumps(signed))
            f.db=dest/'exchange.sqlite3'
            f.env.update(EXCHANGE_DB=str(f.db),EXCHANGE_SANDBOX_DB=str(f.db))
            command(f,'activate-ledger',permit)
            command(f,'init-staff',ok=False)  # The platform service cannot use the recovered sandbox.
            f.start()
            f.release(shop,orders['wechat'])
            review=case.cases(buyer,orders['bank'])[0]
            case.chat(support,review['seq'])
            proposal=f.cmd(support,'bond_propose',order=orders['bank'],review=review['seq'],quantity='1',
                           disposition='resolve_refund',reason='已核对银行卡原路退回')['id']
            f.cmd(case.admin,'bond_review',id=proposal,decision='approved',reason='独立复核')
            self.assertEqual(case.wallet(shop,'merchant_bond',field='held'),99)
            report=expected()
            self.assertEqual(report['mismatches'],0)
            self.assertEqual([(x['channel'],x['actualCents']) for x in report['sandboxCash']],
                             [('alipay','600000'),('bank','600000'),('wechat','600000')])
            with closing(sqlite3.connect(f.db)) as db,db:
                buyer_cash=dict(db.execute('SELECT channel,cents FROM sandbox_cash WHERE uid=?',(bid,)))
                self.assertEqual(buyer_cash,{'alipay':298600,'wechat':297900,'bank':300000})
                self.assertIsNotNone(db.execute('SELECT refund_ref FROM sandbox_receipts WHERE order_id=?',(orders['bank'],)).fetchone()[0])
                db.execute("UPDATE sandbox_cash SET cents=cents+CASE WHEN uid=? THEN -1 ELSE 1 END WHERE channel='bank' AND uid IN (?,?)",(bid,bid,merchant))
            mismatch=expected()
            self.assertEqual(mismatch['mismatches'],2)
            self.assertTrue(all(r['differenceCents']=='0' for r in mismatch['sandboxCash']))
            self.assertEqual({r['owner'] for r in mismatch['issues']},{bid,merchant})
