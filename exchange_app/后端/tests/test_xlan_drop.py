"""Historical XLAN ownership, pre-funded payouts, restart recovery and corruption checks."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
import sqlite3
import time
from urllib.parse import urlencode
import uuid

import test_xlan as credits
from test_platform import PlatformCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from fixture import Instance

BASE='/xlan/drops'
POST='xlan_drop_publish'


class Drops(PlatformCase):
    setUpClass=classmethod(lambda cls:None)
    setUp=credits.PlatformCredits.setUp
    trader=credits.PlatformCredits.trader
    policy=credits.PlatformCredits.policy
    publish=credits.PlatformCredits.publish
    match=credits.PlatformCredits.match
    choose=credits.PlatformCredits.choose
    page=credits.PlatformCredits.page
    sql=credits.PlatformCredits.sql
    spot=credits.PlatformCredits.spot
    audit_fees=credits.PlatformCredits.audit_fees

    def preview(self, who=None, want=200, **values):
        params=dict(asset='USDT',budget='10',cap='100000000',hours=1)
        params.update(values)
        return self.f.api(BASE+'/preview',who if who is not None else self.admin,params,want=want)

    def post(self,q,nonce=None,who=None,server=None,want=200):
        return (server or self.f).cmd(who or self.admin,POST,nonce=nonce,want=want,terms=q['terms'],stamp=q['stamp'])

    def wait(self,key):
        path=BASE+'?scope=platform&campaign='+key
        self.wait_for(lambda:self.f.api(path,self.admin)['items'][0]['state']=='completed')
        return self.f.api(path,self.admin)['items'][0]

    def records(self,t,**opts):
        return self.f.api(BASE+'/receipts?'+urlencode(opts),t)['items']

    def audit(self,expected):
        report=self.f.api('/staff/ledger/audit',self.admin)
        self.assertEqual(report['mismatches'],0,report)
        self.assertEqual(report['dropReceipts'],expected)
        self.audit_fees()
        self.f.cli('audit-wallets')
        self.f.cli('audit-support')

    def prepare(self):
        self.spot()
        self.credit(self.admin,100)
        self.choose(self.b,'earn')
        self.choose(self.s,'earn')
        self.match()
        self.wait_for(lambda:len(self.page(self.b)['items'])==1)
        time.sleep(.04)

    def test_retroactive_distribution_signed_snapshot_conservation_and_support(self):
        self.prepare()
        q=self.preview(budget='10.00000001')
        terms=q['terms']
        self.assertEqual((terms['holders'],terms['recipients'],terms['refund']),(2,2,'0.00000001'))
        # Both sides received XLAN in the same match, 0.01 to the buyer and 0.005 to the seller.
        at=self.sql("SELECT at_ms FROM xlan_settlements WHERE uid=?",(self.uid,))[0][0]
        self.assertEqual(int(terms['totalWeight']),(terms['endMs']-at)*1500000)
        # A burn after the sealed watermark must not take away prior eligibility.
        self.choose(self.b,'auto')
        self.match()
        self.assertEqual(self.page(self.b)['available'],'0')
        nonce=uuid.uuid4().hex
        with ThreadPoolExecutor(5) as group:
            copies=list(group.map(lambda _:self.post(q,nonce=nonce),range(5)))
        self.assertEqual(len(set(r['id'] for r in copies)),1)
        receipt=copies[0]
        done=self.wait(receipt['id'])
        self.assertEqual((done['paid'],done['done']),('10',2))
        self.assertTrue(done['returned'] and done['giveback'])
        self.assertEqual(self.wallet(self.admin),90)
        self.assertEqual(self.wallet(self.admin,'xlan_pool'),0)
        self.assertEqual(self.wallet(self.b,'spot'),D('1106.66666667'))
        self.assertEqual(self.wallet(self.s,'spot'),D('403.13333333'))
        records=self.records(self.admin,scope='platform',campaign=receipt['id'])
        self.assertEqual(len(records),2)
        mine=self.records(self.b)[0]
        self.assertEqual((mine['amount'],mine['closing'],mine['state']),('6.66666667','0.01','credited'))
        view=self.f.api(BASE,self.b)['items'][0]
        self.assertEqual(view['mine'],mine)
        self.assertFalse({'sponsor','debit','giveback','returned'} & view.keys())
        self.assertNotIn('debit',mine)
        self.assertNotIn('owner',view['terms'])
        self.assertEqual(self.records(self.s,id=mine['id']),[])
        self.assertEqual(self.f.api(BASE+'?id='+mine['id'],self.s)['items'],[])
        detail=self.f.api(BASE+'/basis?id='+mine['id'],self.b)
        self.assertEqual(detail['items'][0]['startMs'],at)
        self.assertEqual(detail['weight'],str((terms['endMs']-at)*1000000))
        self.assertEqual(detail['items'][0]['source'],self.page(self.b)['items'][-1]['id'])
        self.f.api(BASE+'/basis?id='+mine['id'],self.s,want=422)
        ref=dict(type='xlan_drop',id=mine['id'])
        self.f.cmd(self.s,'ticket',receipt=ref,body='不属于自己的回执',want=422)
        ticket=self.f.cmd(self.b,'ticket',receipt=ref,body='核对本次空投奖励')['id']
        path='/tickets/'+ticket+'/messages'
        self.assertIsNone(self.f.api(path,self.agent)['caseReceipt'])
        self.f.cmd(self.agent,'claim_ticket',id=ticket)
        card=self.f.api(path,self.agent)['caseReceipt']['current']
        self.assertEqual((card['id'],card['credit']),(mine['id'],mine['credit']))
        self.assertFalse({'opening','closing','owner','debit','weight','changes'} & card.keys())
        self.assertEqual(self.f.api('/tickets/records?type=xlan_drop',self.b)['items'][0]['key'],ref)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.post(q,nonce=nonce),receipt)
        self.assertEqual(self.records(self.b),[mine])
        self.audit(2)

    def test_immutable_cap_boundary_dust_and_no_phantom_reward(self):
        self.prepare()
        before=[self.wallet(t,'spot') for t in [self.b,self.s]]
        self.preview(cap='0.004',budget='0.00000001',want=422)
        tiny=self.preview(budget='0.00000002')
        self.assertEqual(tiny['terms']['recipients'],1)
        self.wait(self.post(tiny)['id'])
        dust=self.records(self.s)[0]
        self.assertEqual((dust['amount'],dust['credit'],dust['state']),('0',None,'dust'))
        self.assertEqual(self.wallet(self.s,'spot'),before[1])
        q=self.preview(cap='0.004',hours=720,budget='12.00000001')
        self.assertEqual(q['terms']['largest'],'6')
        self.wait(self.post(q)['id'])
        for who in [self.b,self.s]:
            r=self.f.api(BASE+'/receipts?limit=1',who)
            self.assertEqual(r['items'][0]['amount'],'6')
            self.assertEqual(len(self.records(who,before=r['next'])),1)
            item=self.f.api(BASE+'/basis?id='+r['items'][0]['id'],who)['items'][0]
            self.assertEqual(item['eligible'],'0.004')
        self.audit(4)

    def test_device_scope_no_replay_and_lost_authorization_resolution(self):
        self.spot()
        self.preview(want=422)
        self.credit(self.admin,50)
        self.preview(want=422)
        self.choose(self.b,'earn')
        self.match()
        time.sleep(.03)
        for who in [self.b,self.agent]:
            self.preview(who,want=403)
            self.f.api(BASE+'?scope=platform',who,want=403)
            self.f.api(BASE+'/receipts?scope=platform',who,want=403)
        for extra in [dict(budget='0'),dict(asset='XLAN'),dict(cap='100000000.1'),dict(hours=2),dict(budget='51')]:
            self.preview(want=422,**extra)
        self.f.api(BASE,want=401)
        self.f.api(BASE+'?uid='+self.uid,self.b,want=422)
        q=self.preview()
        self.post(q,who=self.b,want=403)
        for value in [dict(budget='3'),dict(endMs=q['terms']['endMs']+5),dict(through='10'),dict(holders=4),dict(cap='1')]:
            self.post({**q,'terms':{**q['terms'],**value}},want=422)
        body=dict(kind=POST,terms=q['terms'],stamp=q['stamp'])
        pending=uuid.uuid4().hex
        self.assertEqual(self.f.api(BASE+'/resolve',self.admin,body,pending)['status'],'abandoned')
        self.post(q,nonce=pending,want=409)
        self.assertEqual(self.wallet(self.admin),50)
        other=self.preview(hours=168)
        nonce=uuid.uuid4().hex
        ack=self.post(q,nonce=nonce)
        self.wait(ack['id'])
        self.assertEqual(self.f.api(BASE+'/resolve',self.admin,body,nonce)['item'],ack)
        self.post(q,want=422)
        self.post(other,want=422)
        self.assertEqual(self.wallet(self.admin),40)
        self.audit(1)

    def test_dynamic_admin_factor_is_checked_at_debit_and_excluded_from_recovery(self):
        from authenticator_fixture import enable, otp, setup
        self.prepare()
        f=self.f
        q=self.preview(budget='3')
        self.assertIs(q['authenticatorRequired'],False)
        factor=setup(f,self.admin,f.staff['平台管理员'])
        self.assertTrue(enable(f,self.admin,factor)['enabled'])
        self.assertIs(self.preview()['authenticatorRequired'],True)
        nonce=uuid.uuid4().hex
        body=dict(kind=POST,terms=q['terms'],stamp=q['stamp'])
        # Enrolling after preview must invalidate a one-factor approval.
        f.api('/command',self.admin,body,nonce,want=428)
        f.api('/command',self.admin,{**body,'verification':dict(authenticatorCode='bad')},nonce,want=422)
        self.assertEqual(self.sql('SELECT failures FROM account_authenticators'),[(1,)])
        self.assertEqual(self.wallet(self.admin),100)
        self.assertEqual(self.sql('SELECT COUNT(*) FROM xlan_drops'),[(0,)])
        proof=dict(authenticatorCode=otp(factor['setupKey']))
        ack=f.api('/command',self.admin,{**body,'verification':proof},nonce)
        self.wait(ack['id'])
        self.assertEqual(self.wallet(self.admin),97)
        self.assertEqual(self.sql('SELECT failures FROM account_authenticators'),[(0,)])
        self.assertEqual(f.api(BASE+'/resolve',self.admin,body,nonce)['item'],ack)
        self.assertEqual(f.api('/command',self.admin,body,nonce),ack)
        another=self.preview(budget='6')
        f.cmd(self.admin,POST,terms=another['terms'],stamp=another['stamp'],verification=proof,want=422)
        self.assertEqual(self.wallet(self.admin),97)
        self.audit(2)

    # Compare the server time integral with an independent Decimal replay.
    def test_full_burn_then_reearn_segment_paging_and_native_asset(self):
        self.prepare()
        self.credit(self.admin,1,native=True)
        self.choose(self.b,'auto')
        self.match()
        time.sleep(.02)
        self.match()
        time.sleep(.02)
        self.choose(self.b,'earn')
        self.match()
        time.sleep(.03)
        q=self.preview(asset='ETH',hours=24,budget='0.12345678',cap='0.015')
        receipt=self.post(q)
        done=self.wait(receipt['id'])
        r=self.records(self.b)[0]
        spans=[]
        cursor=0
        while cursor is not None:
            result=self.f.api(BASE+'/basis?'+urlencode(dict(id=r['id'],limit=1,offset=cursor)),self.b)
            cursor=result['next']
            spans.extend(result['items'])
        self.assertEqual(len(spans),3)
        self.assertEqual([v['eligible'] for v in spans],['0.01','0.01','0.015'])
        self.assertLess(spans[0]['endMs'],spans[1]['startMs'])
        weight=sum((v['endMs']-v['startMs'])*int(D(v['eligible'])*10**8) for v in spans)
        self.assertEqual(str(weight),r['weight'])
        self.assertEqual(D(r['amount'])*10**8,12345678*weight//int(r['totalWeight']))
        self.assertEqual(self.wallet(self.admin,'funding','ETH'),1-D(done['paid']))
        self.assertEqual(self.wallet(self.s,'spot','ETH'),D('0.6')+D(self.records(self.s)[0]['amount']))
        self.assertEqual(self.wallet(self.admin,'xlan_pool','ETH'),0)
        self.assertEqual(self.page(self.b)['available'],'0.02')
        self.audit(2)

    def test_receipts_immutable_and_independent_restore_rejects_tampering(self):
        self.prepare()
        key=self.post(self.preview())['id']
        self.wait(key)
        self.audit(2)
        pin=command(self.f,'ledger-backup-authority')['authority']
        sk=self.f.path/'recovery.key'
        recipient=command(self.f,'ledger-recovery-key',sk)['recipient']
        archive=self.f.path/'archive'
        command(self.f,'backup-ledger',recipient,str(archive))
        released=self.f.path/'restored'
        command(self.f,'restore-ledger',str(archive),pin,str(sk),str(released))
        self.assertEqual(command(self.f,'audit-wallets',db=released/'exchange.sqlite3')['dropReceipts'],2)
        for index,(trigger,sql) in enumerate([
            ('xlan_drop_receipt_lock',"UPDATE xlan_drop_receipts SET weight='12'"),
            ('xlan_drop_immutable',"UPDATE xlan_drops SET terms=json_set(terms,'$.cap','0.1')"),
            (None,"UPDATE movements SET ref='other' WHERE wallet='spot' AND reason='持币空投奖励'"),
            (None,'DROP TABLE xlan_drop_receipts')
        ]):
            path=self.f.path/f'damaged{index}.db'
            with closing(sqlite3.connect(self.f.db)) as src, closing(sqlite3.connect(path)) as db,db:
                src.backup(db)
                if trigger:
                    with self.assertRaises(sqlite3.IntegrityError):db.execute(sql)
                    db.execute('DROP TRIGGER '+trigger)
                    if index==1: db.execute('DROP TRIGGER xlan_drop_monotone')
                db.execute(sql)
            command(self.f,'audit-wallets',db=path,ok=False)


class DropBatches(PlatformCase):
    sandbox=True
    setUpClass=classmethod(lambda cls:None)
    preview=Drops.preview
    post=Drops.post
    wait=Drops.wait
    records=Drops.records
    sql=Drops.sql

    def setUp(self):
        self.f=Instance(sandbox=True).__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.admin=self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        self.f.cmd(self.admin,'sandbox_admin_fund')

    def test_multi_process_resume_at_16_with_frozen_inbound_and_zero_duplicate_credits(self):
        self.f.cmd(self.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=500,takerPpm=1000,expected='0')
        maker,_,_=self.user('counter')
        self.f.cmd(maker,'sandbox_fund')
        self.move(maker,'futures',900)
        self.order(maker,'sell','4',100,sym='SOL',venue='perp',leverage=5)
        people=[]
        for i in range(20):
            t,uid,_=self.user('holder'+str(i))
            people.append((t,uid))
            self.f.cmd(t,'sandbox_fund')
            self.move(t,'futures',100)
            self.f.cmd(t,'set_xlan_mode',mode='earn',expected='0')
            self.order(t,'buy','.2',100,sym='SOL',venue='perp',leverage=5)
        self.f.cmd(self.admin,'user_control',target=people[0][1],field='frozen',value=True,reason='测试冻结期间到账')
        q=self.preview(budget='26',cap='0.0005')
        self.assertEqual(q['terms']['holders'],20)
        self.sql("""CREATE TRIGGER block_second_batch BEFORE INSERT ON xlan_drop_receipts WHEN NEW.ordinal=18
            BEGIN SELECT RAISE(ABORT,'interrupted payment');END""")
        nonce=uuid.uuid4().hex
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:
            results=list(pool.map(lambda f:self.post(q,nonce,server=f),[self.f,peer]))
            self.assertEqual(results[0],results[1])
            self.wait_for(lambda:self.sql('SELECT done FROM xlan_drops')==[(16,)])
            self.assertEqual(self.sql("SELECT count(*) FROM movements WHERE reason='持币空投奖励'"),[(32,)])
            self.f.cli('audit-wallets')
        self.f.stop()
        self.sql('DROP TRIGGER block_second_batch')
        self.f.start()
        finished=self.wait(results[0]['id'])
        self.assertEqual(finished['done'],20)
        self.assertEqual(self.wallet(self.admin),1000-D(finished['paid']))
        self.assertEqual(self.wallet(self.admin,'xlan_pool'),0)
        entries=self.records(self.admin,scope='platform',limit=50)
        self.assertEqual(len({r['credit'] for r in entries}),20)
        self.assertEqual(sum(D(r['amount']) for r in entries),D(finished['paid']))
        for t,uid in people:
            self.assertEqual(self.wallet(t,'spot'),D(self.records(t)[0]['amount']))
        self.move(people[0][0],'funding','0.00000001',source='spot',want=403)
        self.assertEqual(self.post(q,nonce),results[0])
        self.f.cli('audit-wallets')
        self.f.cli('audit-trade-fees')
