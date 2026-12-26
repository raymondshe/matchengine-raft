"""Lifetime order eligibility through public quotes, authenticated checkout and escrow settlement."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from threading import Barrier
from urllib.parse import urlencode
import json
import sqlite3
import subprocess
import uuid

import fixture
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_c2c_offers import authorize, booking, take

RAILS = ('bank', 'alipay', 'wechat')
FIRST = dict(min=0, max=0)
VETERAN = dict(min=1, max=None)


def advertise(f, token, limits, price='7', side='sell', want=200, **overrides):
    fields = dict(side=side, price=price, minimum='1', maximum='10', quantity='20',
                  methods=list(RAILS), payAccounts={r: 'test-instructions-'+r for r in RAILS})
    return f.cmd(token, 'ad', want=want, **{**fields, 'orderLimits': limits, **overrides})


def market(f, user='', **params):
    return f.api('/c2c/market?' + urlencode(params), user)


def ids(page):
    return [v['id'] for v in page['items']]


def settle(f, buyer, seller, order):
    f.cmd(buyer, 'p2p_step', id=order, step='paid', payerReference='TEST-'+order[:10])
    f.release(seller, order)


class Experience(AdHelpers):
    def setUp(self):
        super().setUp()
        self.m, self.mid = self.merchant('条件商家')
        self.b, self.bid, _ = self.user('交易条件账户')
        self.first = advertise(self.f, self.m, FIRST)['id']
        self.veteran = advertise(self.f, self.m, VETERAN, price='7.1')['id']

    def test_first_trade_across_three_rails_preview_commit_receipt_and_history(self):
        f, b, m = self.f, self.b, self.m
        guest = market(f, owner=self.mid)
        self.assertEqual((ids(guest),guest['shop']['sellAds']), ([self.veteran],1))
        self.assertNotIn('completedOrders',guest)
        self.assertEqual([a['id'] for a in f.api('/ads')], [self.veteran])
        self.assertEqual(f.api('/ads')[0]['orderLimits'], VETERAN)
        self.assertEqual(set(ids(market(f,m,personal=1,owner=self.mid))), {self.first,self.veteran})
        for rail in RAILS:
            page=market(f,b,personal=1,channel=rail)
            self.assertEqual([(i['orderLimits'],i['experienceEligible']) for i in page['items']],[(FIRST,True),(VETERAN,False)])
            self.assertEqual(ids(market(f,b,tradable=1,beginner=1,channel=rail)),[self.first])
            self.assertEqual(self.preview(b,'2',rail=rail)['orderLimits'], FIRST)
            authorize(f,b,self.veteran,channel=rail,price='7.1',want=409)
            f.cmd(b,'p2p_order',ad=self.veteran,channel=rail,quantity='2',want=409)
        q = authorize(f,b,self.first,channel='wechat')
        raw = f.cmd(b,'p2p_order',ad=self.first,quantity='2',channel='bank')['id']
        stale = self.preview(b,'2',rail='alipay')
        q2 = authorize(f,b,self.first,channel='alipay')
        modified=booking(q);del modified['approved']['orderLimits']
        f.api('/command',b,modified,uuid.uuid4().hex,want=422)
        chosen=take(f,b,q)['id']
        self.assertEqual(market(f,b,personal=1)['completedOrders'],'0')
        settle(f,b,m,raw)
        self.assertEqual(market(f,m,personal=1)['completedOrders'],'1')
        self.assertEqual(ids(market(f,b,beginner=1)),[])
        self.assertNotIn(self.first,ids(market(f,b,personal=1,owner=self.mid)))
        self.assertIn(self.first,ids(market(f,m,personal=1,owner=self.mid)))
        for rail in RAILS:
            self.assertEqual(ids(market(f,b,tradable=1,channel=rail)),[self.veteran])
            self.assertEqual(self.preview(b,'2',rail=rail)['ad'],self.veteran)
            authorize(f,b,self.first,channel=rail,want=409)
        take(f,b,q2,want=409); self.place(b,stale,want=409)
        f.cmd(b,'p2p_order',ad=self.first,channel='bank',quantity='2',want=409)
        settle(f,b,m,chosen)
        self.assertEqual(self.read(b,chosen)['experienceAtOrder'],dict(eligible=True,limits=FIRST,completed='0'))
        self.assertEqual(self.read(m,chosen)['experienceAtOrder'],dict(eligible=True,limits=FIRST))
        self.read(self.support,chosen,want=404)
        self.assertEqual(self.read(self.admin,chosen)['experienceAtOrder']['completed'],'0')
        fresh=self.place(b,self.preview(b,'2',rail='alipay'))['id']
        self.assertEqual(self.read(b,fresh)['experienceAtOrder']['completed'],'2')
        f.cmd(b,'p2p_step',id=fresh,step='cancel')
        self.assertEqual(market(f,b,personal=1)['completedOrders'],'2')
        s=self.audit()['summary'];self.assertEqual((s['experienceOrders'],s['experienceDifferences'],s['mismatches']),(3,0,0))

    def test_sell_capacity_cents_payee_and_both_roles_use_settlement(self):
        f,b,m=self.f,self.b,self.m
        ad=advertise(f,m,FIRST,side='buy',minimum='.99',maximum='2')['id']
        qualified=advertise(f,m,VETERAN,side='buy',minimum='.99',maximum='2')['id']
        self.assertEqual(ids(market(f,b,side='sell',tradable=1)),[])
        self.credit(b,Decimal('.999999'))
        for rail in RAILS:
            fields=dict(side='sell',tradable=1,unit='CNY',channel=rail)
            page=market(f,b,amount='7',**fields)
            self.assertEqual([(r['id'],r['tradableQuantity']) for r in page['items']],[(ad,'0.999999')])
            self.assertEqual(ids(market(f,b,amount='7.01',**fields)),[])
            self.assertEqual(self.preview(b,'7','CNY','sell',rail)['ad'],ad)
            q=authorize(f,b,ad,amount='7',unit='CNY',side='sell',channel=rail,payment='TEST-RECIPIENT')
            self.assertEqual((q['quantity'],q['orderLimits']),('0.999999',FIRST))
        sold=take(f,b,q,payment='TEST-RECIPIENT')['id']
        self.assertEqual(self.read(b,sold)['experienceAtOrder']['completed'],'0')
        self.assertNotIn('completed',self.read(m,sold)['experienceAtOrder'])
        settle(f,m,b,sold)
        for t in (b,m):self.assertEqual(market(f,t,personal=1)['completedOrders'],'1')
        self.assertEqual(ids(market(f,b,side='sell',personal=1)),[qualified])
        self.assertEqual(ids(market(f,b,side='sell',tradable=1)),[])
        self.assertEqual(ids(market(f,b,side='buy',tradable=1)),[self.veteran])
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_private_filters_ordered_paging_blocks_account_state_and_wrong_device(self):
        f,b,m=self.f,self.b,self.m
        other,_,_=self.user('另一位顾客')
        additional=advertise(f,m,FIRST,price='7.2')['id']
        for flag in ('personal','tradable','beginner'):
            f.api('/c2c/market?'+flag+'=1',want=401)
            f.api('/c2c/market?'+flag+'=0',b,want=422)
            f.api('/c2c/market?'+flag+'=1',b,device=uuid.uuid4().hex*2,want=401)
        query=dict(tradable=1,limit=1,channel='bank')
        one=market(f,b,**query);cursor=one['next']
        self.assertEqual(ids(one),[self.first])
        self.assertEqual(ids(market(f,b,cursor=cursor,**query)),[additional])
        for token,args in [(other,query),(b,{**query,'beginner':1}),(b,dict(personal=1,channel='bank',limit=1))]:
            f.api('/c2c/market?'+urlencode({**args,'cursor':cursor}),token,want=422)
        self.assertEqual(ids(market(f,m,tradable=1)),[])
        f.cmd(self.admin,'user_control',target=self.bid,field='frozen',value=True,reason='限制下单')
        self.assertEqual(ids(market(f,b,tradable=1)),[])
        f.cmd(self.admin,'user_control',target=self.bid,field='frozen',value=False,reason='核验完成')
        self.assertEqual(ids(market(f,b,tradable=1)),[self.first,additional])
        f.cmd(b,'c2c_set_block',peer=self.mid,blocked=True,expectedRevision='0',reason='payment')
        self.assertEqual(ids(market(f,b,tradable=1)),[])
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_edition_bounds_clear_and_limits_survive_restart_and_acknowledgement(self):
        f,m=self.f,self.m
        for bad in [None,{'min':-1,'max':None},{'min':True},{'min':2,'max':1},{'min':2.1},{'min':0,'max':4294967296},{'min':'2'},{'min':1,'max':None,'other':1}]:
            advertise(f,m,bad,want=422)
        original=self.terms(m,self.first)
        self.assertEqual(original['orderLimits'],FIRST)
        self.assertEqual(next(a for a in self.me(m)['ads'] if a['id']==self.first)['orderLimits'],FIRST)
        same=self.edit(m,original,price='7.03');self.assertEqual(same['orderLimits'],FIRST)
        self.edit(m,original,price='7.02',want=409)
        r=self.edit(m,self.terms(m,self.first),orderLimits={'min':2,'max':4})
        self.assertEqual(r['orderLimits'],{'min':2,'max':4})
        self.manage(m,self.terms(m,self.first),'pause')
        self.manage(m,self.terms(m,self.first),'resume')
        final=self.edit(m,self.terms(m,self.first),orderLimits={'min':0,'max':None})
        f.stop();f.start()
        history=self.detail(self.admin,self.first)
        self.assertNotIn('orderLimits',history['current'])
        self.assertIn(final['id'],ids(market(f,owner=self.mid)))
        previous=[r.get('orderLimits') for r in history['history']]
        self.assertEqual(previous,[None,{'min':2,'max':4},{'min':2,'max':4},{'min':2,'max':4},FIRST,FIRST])
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_three_unpaid_cancellations_do_not_create_experience_or_executable_quotes(self):
        f,b=self.f,self.b
        for rail in RAILS:
            oid=f.cmd(b,'p2p_order',ad=self.first,quantity='2',channel=rail)['id']
            f.cmd(b,'p2p_step',id=oid,step='cancel',cancelReason='buyer_changed',unpaid=True)
        self.assertEqual(market(f,b,personal=1)['completedOrders'],'0')
        self.assertTrue(f.api('/p2p/me?c2c=paged',b)['cancellation']['restricted'])
        self.assertEqual(ids(market(f,b,beginner=1)),[self.first])
        self.assertEqual(ids(market(f,b,beginner=1,tradable=1)),[])
        self.preview(b,'2',want=422)
        self.assertEqual(self.audit()['summary']['mismatches'],0)

    def test_a_previously_migrated_ledger_with_missing_admission_data_cannot_be_reinitialized(self):
        for damage in ('epoch','tables'):
            copied=self.f.path/(damage+'.sqlite3')
            with closing(sqlite3.connect(self.f.db)) as src, closing(sqlite3.connect(copied)) as db, db:
                src.backup(db)
                if damage=='epoch':
                    db.execute('DROP TRIGGER c2c_experience_retain_epoch')
                    db.execute('DELETE FROM c2c_experience_epoch')
                else:
                    names=db.execute("SELECT name FROM sqlite_schema WHERE type='trigger' AND (name GLOB 'c2c_experience_*' OR name='c2c_ad_limits_inherit')").fetchall()
                    for (name,) in names:db.execute('DROP TRIGGER '+name)
                    db.execute('DROP VIEW c2c_experience_now')
                    for name in ('c2c_order_eligibility','c2c_ad_limits','c2c_experience','c2c_experience_epoch'):
                        db.execute('DROP TABLE '+name)
            env={**self.f.env,'EXCHANGE_DB':str(copied)}
            audit=subprocess.run([fixture.BIN,'audit-c2c'],env=env,capture_output=True,text=True)
            self.assertNotEqual(audit.returncode,0)
            self.assertIn('experience_schema',audit.stdout)
            start=subprocess.run([fixture.BIN,'init-staff'],env=env,capture_output=True,text=True)
            self.assertNotEqual(start.returncode,0)
            self.assertIn('C2C 成交条件数据不完整',start.stderr)
            with closing(sqlite3.connect(copied)) as db:
                present=db.execute("SELECT 1 FROM sqlite_schema WHERE name='c2c_experience_epoch'").fetchone()
                if damage=='tables':self.assertIsNone(present)
                else:self.assertEqual(db.execute('SELECT count(*) FROM c2c_experience_epoch').fetchone(),(0,))

    def test_two_writers_release_versus_booking_and_audit_rejects_private_copy_tamper(self):
        f,b,m=self.f,self.b,self.m
        old=f.cmd(b,'p2p_order',ad=self.first,quantity='2',channel='bank')['id']
        f.cmd(b,'p2p_step',id=old,step='paid',payerReference='PENDING-RELEASE')
        nonce=uuid.uuid4().hex;proof=f.release_proof(m,old,nonce)
        request=booking(authorize(f,b,self.first))
        gate=Barrier(2)
        with second_service(f) as peer, ThreadPoolExecutor(2) as pool:
            def release():
                gate.wait(timeout=5)
                return peer.cmd(m,'p2p_step',id=old,nonce=nonce,step='release',verification=proof)
            def book():
                gate.wait(timeout=5)
                return f.api('/command',b,request,uuid.uuid4().hex,want=(200,409))
            a=pool.submit(release);z=pool.submit(book);a.result();result=z.result()
            peer.cmd(m,'p2p_step',id=old,nonce=nonce,step='release',verification=proof)
        if 'id' in result:self.assertEqual(self.read(b,result['id'])['experienceAtOrder']['completed'],'0')
        else:self.assertIn('单数',result['error'])
        self.assertEqual(market(f,b,personal=1)['completedOrders'],'1')
        self.assertEqual(self.audit()['summary']['mismatches'],0)
        copied=f.path/'modified-eligibility.sqlite3'
        with closing(sqlite3.connect(f.db)) as src, closing(sqlite3.connect(copied)) as db, db:
            src.backup(db)
            with self.assertRaises(sqlite3.DatabaseError):db.execute('DELETE FROM c2c_order_eligibility')
            db.execute('DROP TRIGGER c2c_experience_keep_count')
            db.execute('UPDATE c2c_experience SET completed=completed+1 WHERE uid=?',(self.bid,))
        run=subprocess.run([fixture.BIN,'audit-c2c'],env={**f.env,'EXCHANGE_DB':str(copied)},capture_output=True,text=True)
        self.assertNotEqual(run.returncode,0)
        checks={s for line in run.stdout.splitlines() for s in json.loads(line).get('account',{}).get('checks',[])}
        self.assertTrue({'experience_schema','experience_fill'}<=checks,checks)


class SandboxExperience(AdHelpers):
    sandbox=True

    def test_sandbox_payments_count_only_after_release_and_preserve_all_three_rail_receipts(self):
        m,_=self.merchant('沙盒广告方')
        b,_,_=self.user('沙盒对手条件');f=self.f
        f.cmd(b,'sandbox_fund')
        for j,rail in enumerate(RAILS):
            side='buy' if j==1 else 'sell'
            limits={'min':j,'max':j}
            ad=advertise(f,m,limits,side=side)['id']
            direction='sell' if side=='buy' else 'buy'
            self.assertIn(ad,ids(market(f,b,tradable=1,side=direction,channel=rail)))
            q=self.preview(b,'2',side=direction,rail=rail)
            self.assertEqual((q['orderLimits'],q['ad']),(limits,ad))
            oid=self.place(b,q)['id']
            buyer,seller=(m,b) if side=='buy' else (b,m)
            f.cmd(buyer,'sandbox_pay',id=oid)
            self.assertEqual(market(f,b,personal=1)['completedOrders'],str(j))
            f.release(seller,oid)
            self.assertEqual(self.read(b,oid)['experienceAtOrder']['completed'],str(j))
        self.assertEqual([market(f,t,personal=1)['completedOrders'] for t in (b,m)],['3','3'])
        self.assertEqual(self.audit()['summary']['mismatches'],0)
