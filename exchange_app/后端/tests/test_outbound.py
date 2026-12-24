"""Personal exit controls on signed local HTTP, without real mail or funds."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from decimal import Decimal
import sqlite3
import re
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_wallet_pay import BASE, authorization, op
from authenticator_fixture import setup, enable, otp
from test_email_security import new_device

ROOT='/wallets/outbound'

def policy(f,token,amount='10',asset='USDT',action='limit',days=0):
    if action=='lock':
        asset='ALL'
    return dict(asset=asset,revision=f.api(ROOT,token)['summary']['revision'],
                amount=amount if action=='limit' else '',action=action,days=days)

def issue(f,t,q,k):
    r=f.api(ROOT+'/challenge',t,q,k)
    assert r['terms']==q and r['delivery']=='local-mailbox'
    text=(f.path/'mailbox'/(r['challenge']+'.eml')).read_text()
    assert r['description'] in text
    return dict(terms=q,challenge=r['challenge'],code=re.search(r'验证码 (\d{8})',text)[1])

def apply(f,t,*args,**kwargs):
    q=policy(f,t,*args,**kwargs)
    k=op()
    d=issue(f,t,q,k)
    a=f.api(ROOT+'/confirm',t,d,k)
    assert a==f.api(ROOT+'/confirm',t,d,k)
    assert a['item']==f.api(ROOT+'/resolve',t,q,k)['item']
    return a['item']

def summary(f,t,asset='USDT'):
    return next(v for v in f.api(ROOT,t)['summary']['assets'] if v['asset']==asset)

class Outbound(ExpressCase):
    sandbox=True
    def setUp(self):
        super().setUp()
        self.a,self.uid,self.account=self.user('转出测试')
        self.b,self.peer,_=self.user('收款测试')
        for t in (self.a,self.b):
            self.f.cmd(t,'sandbox_fund')

    def payment(self,qty,token=None,asset='USDT'):
        f=self.f
        k=op()
        q=f.cmd(self.b,'pay_request',amount=qty,asset=asset)
        return authorization(f,token or self.a,q,k),k

    def check(self,rules,events):
        r=self.f.api('/staff/ledger/audit',self.admin)
        self.assertEqual((r['outboundRules'],r['outboundEvents'],r['mismatches']),(rules,events,0),r)
        self.f.cli('audit-wallets')

    def test_revision_mail_delay_cancellation_stale_challenge_and_isolation(self):
        f,a=self.f,self.a
        q=policy(f,a,'0.00000001')
        for change in [dict(asset='ALL'),dict(asset='XLAN'),dict(amount='-1'),dict(amount='0.000000001'),
                       dict(action='unlock'),dict(days=1),dict(amount='none'),dict(amount='01'),
                       dict(action='lock',asset='ALL',days=8,amount='')]:
            f.api(ROOT+'/challenge',a,{**q,**change},op(),want=422)
        f.api(ROOT+'/challenge',self.admin,q,op(),want=403)
        k=op()
        d=issue(f,a,q,k)
        f.api(ROOT+'/confirm',a,{**d,'terms':{**q,'amount':'5'}},k,want=422)
        f.api(ROOT+'/confirm',a,d,op(),want=422)
        other=op()
        stale=issue(f,a,{**q,'asset':'ETH'},other)
        r=f.api(ROOT+'/confirm',a,d,k)['item']
        self.assertEqual((r['prior'],r['amount'],r['created']),(None,q['amount'],r['starts']))
        f.api(ROOT+'/confirm',a,stale,other,want=422)
        f.api(ROOT+'/resolve',a,{**q,'amount':'10'},k,want=422)
        r=apply(f,a,'4')
        self.assertEqual(r['starts']-r['created'],86400)
        s=summary(f,a)
        self.assertEqual((s['remaining'],s['pending']['limit']),('0.00000001','4'))
        f.api(ROOT+'/challenge',a,policy(f,a,'0'),op(),want=422)
        apply(f,a,action='cancel')
        self.assertIsNone(summary(f,a)['pending'])
        r=apply(f,a,'none')
        self.assertIsNone(summary(f,a)['pending']['limit'])
        self.assertEqual(r['starts']-r['created'],86400)
        apply(f,a,action='cancel')
        apply(f,a,'0')
        self.assertEqual(summary(f,a)['remaining'],'0')
        self.assertEqual(summary(f,self.b)['limit'],None)
        got=[]
        p=ROOT+'?limit=2'
        while True:
            z=f.api(p,a)
            got.extend(i['revision'] for i in z['items'])
            if not z['next']:break
            p=ROOT+'?limit=2&before='+z['next']
        self.assertEqual(got,list('654321'))
        self.check(6,0)

    def test_abandoned_confirmation_late_reply_and_device_change(self):
        f,a=self.f,self.a
        k,q=op(),policy(f,a)
        d=issue(f,a,q,k)
        self.assertTrue(f.api(ROOT+'/resolve',a,q,k)['closed'])
        f.api(ROOT+'/confirm',a,d,k,want=409)
        f.api(ROOT+'/challenge',a,q,k,want=409)
        k=op()
        d=issue(f,a,q,k)
        nxt=new_device()
        token=f.api('/login',data={**self.account,**f.email_proof('device',self.account,nxt)},device=nxt)['token']
        f.api(ROOT+'/confirm',a,d,k,want=401)
        f.api(ROOT+'/confirm',token,d,k,device=nxt,want=422)
        self.check(0,0)

    def test_factor_bound_to_exact_approval(self):
        f,a=self.f,self.a
        cfg=setup(f,a,self.account)
        enable(f,a,cfg)
        k,q=op(),policy(f,a)
        d=issue(f,a,q,k)
        f.api(ROOT+'/confirm',a,d,k,want=428)
        d['authenticatorCode']=otp(cfg['setupKey'])
        self.assertTrue(f.api(ROOT+'/confirm',a,d,k)['item']['authenticator'])
        self.check(1,0)

    def test_shared_writer_prevents_double_spend_of_quota(self):
        f,a=self.f,self.a
        apply(f,a,'10')
        jobs=[self.payment('6'),self.payment('6')]
        with second_service(f) as peer,ThreadPoolExecutor(2) as pool:
            gate=Barrier(2)
            def send(args):
                server,(d,k)=args
                gate.wait(10)
                return server.api(BASE+'/confirm',a,d,k,want=(200,422))
            results=list(pool.map(send,zip((peer,f),jobs)))
        self.assertEqual(sum('id' in r for r in results),1)
        self.assertEqual(self.wallet(a),Decimal('994'))
        self.assertEqual(self.wallet(self.b),Decimal('1006'))
        d,k=jobs[next(i for i,r in enumerate(results) if 'id' in r)]
        f.api(BASE+'/confirm',a,d,k)
        s=summary(f,a)
        self.assertEqual((s['held'],s['settled'],s['remaining']),('0','6','4'))
        self.assertGreater(s['nextExpiry'],f.api(ROOT,a)['serverNow']+86200)
        d,k=self.payment('4')
        f.api(BASE+'/confirm',a,d,k)
        self.assertEqual(summary(f,a)['remaining'],'0')
        self.assertEqual(summary(f,self.b)['settled'],'0')
        self.check(1,2)
# Selling in C2C uses the seller's capacity even when the buyer is the actor.
    def test_seller_market_clipping_cancel_release_and_existing_escrow_under_lock(self):
        f,a=self.f,self.a
        m,mid=self.merchant('转出商家')
        ad=self.ad(m,'7')
        stale=self.preview(a,'11')
        apply(f,m,'10.00000099')
        def sell_ads():
            return [r for r in f.api('/c2c/market?side=buy&owner='+mid)['items'] if r['id']==ad]
        self.assertEqual(sell_ads()[0]['remaining'],'10')
        self.assertIsNone(self.preview(a,'11'))
        self.place(a,stale,want=(422,409))
        oid=self.place(a,self.preview(a,'6'))['id']
        self.assertEqual(summary(f,m)['held'],'6')
        self.assertEqual(sell_ads()[0]['remaining'],'4')
        f.cmd(a,'p2p_step',id=oid,step='cancel')
        self.assertEqual(summary(f,m)['remaining'],'10.00000099')
        oid=self.place(a,self.preview(a,'10'))['id']
        self.assertEqual(sell_ads(),[])
        f.cmd(a,'sandbox_pay',id=oid)
        r=apply(f,m,action='lock',days=7)
        self.assertEqual(r['ends']-r['created'],604800)
        f.release(m,oid)
        s=summary(f,m)
        self.assertEqual((s['held'],s['settled'],s['remaining']),('0','10','0.00000099'))
        rows=f.api(ROOT+'/usage?asset=USDT',m)['items']
        self.assertEqual([(v['phase'],v['active']) for v in rows],
                         [('settled',True),('hold',False),('released',False),('hold',False)])
        self.assertEqual(f.api(ROOT+'/usage?id='+oid,a)['items'],[])
        self.assertEqual(self.audit()['summary']['mismatches'],0)
        self.check(2,4)

    def test_sale_and_payment_share_limit_lock_all_coins_incoming_and_transfers_open(self):
        f,a=self.f,self.a
        m,_=self.merchant('收币店')
        self.ad(m,'7',side='buy')
        d,k=self.payment('4')
        apply(f,a,'10')
        oid=self.place(a,self.preview(a,'7',side='sell'))['id']
        self.preview(a,'4',side='sell',want=422)
        f.api(BASE+'/confirm',a,d,k,want=422)
        f.cmd(m,'p2p_step',id=oid,step='cancel')
        f.api(BASE+'/confirm',a,d,k)
        f.cmd(a,'sandbox_trade_assets')
        apply(f,a,'0','BTC')
        q=f.cmd(self.b,'pay_request',asset='BTC',amount='0.00000001')
        f.api(BASE+'/challenge',a,q,op(),want=422)
        d,k=self.payment('0.01',asset='ETH')
        r=apply(f,a,action='lock',days=2)
        self.assertEqual(f.api(ROOT,a)['summary']['lockedUntil'],r['ends'])
        f.api(BASE+'/confirm',a,d,k,want=422)
        f.api(ROOT+'/challenge',a,policy(f,a,action='lock',days=1),op(),want=422)
        self.preview(a,'1',side='sell',want=422)
        k=op()
        q=f.cmd(a,'pay_request',asset='USDT',amount='5')
        f.api(BASE+'/confirm',self.b,authorization(f,self.b,q,k),k)
        self.move(a,'spot',1)
        self.assertEqual(summary(f,a)['remaining'],'6')
        self.check(3,4)

    def test_support_card_and_admin_read_only(self):
        f,a=self.f,self.a
        r=apply(f,a,'512.3456')
        ref=dict(id=r['id'],type='outbound')
        for t in [self.b,self.support]:
            f.api(ROOT+'?uid='+self.uid,t,want=403)
            f.api(ROOT+'?scope=platform',t,want=403)
            f.api(ROOT+'/usage?scope=platform',t,want=403)
        f.api('/tickets/receipt',self.b,ref,want=422)
        f.api(ROOT+'/challenge',self.support,policy(f,a,'1'),op(),want=403)
        self.assertEqual(f.api(ROOT+'?scope=platform&uid='+self.uid,self.admin)['items'],[r])
        self.assertEqual(f.api('/tickets/records?type=outbound',a)['items'][0]['key']['id'],r['id'])
        tid=f.cmd(a,'ticket',receipt=ref,body='请核对转出保护生效时间')['id']
        path='/tickets/'+tid+'/messages'
        self.assertIsNone(f.api(path,self.support)['caseReceipt'])
        f.cmd(self.support,'claim_ticket',id=tid)
        case=f.api(path,self.support)['caseReceipt']
        self.assertEqual(case['current']['amount'],'1')
        for field in ['512.3456','challenge','authenticator','nonce','fingerprint','@']:
            self.assertNotIn(field,str(case))
        self.check(1,0)
        f.cli('audit-support')

    def test_reconciliation_rejects_modified_evidence(self):
        f,a=self.f,self.a
        apply(f,a,'1')
        d,k=self.payment('1')
        f.api(BASE+'/confirm',a,d,k)
        self.check(1,1)
        with closing(sqlite3.connect(f.db)) as db, db:
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute("UPDATE outbound_events SET quantity=1")
            db.rollback()
            for table,col,value in [('events','quantity','1'),('rules','fingerprint',"'0'"+"||substr(hex(zeroblob(32)),2)")]:
                name='outbound_'+table
                trg='outbound_'+table[:-1]+'_fixed'
                ddl=db.execute("SELECT sql FROM sqlite_schema WHERE name=?",(trg,)).fetchone()[0]
                db.execute('DROP TRIGGER '+trg)
                db.execute('UPDATE '+name+' SET '+col+'='+value)
                db.execute(ddl)
            db.commit()
        self.assertGreater(f.api('/staff/ledger/audit',self.admin)['mismatches'],0)
# Override only SQLite's clock on a read-only test connection. No wall clock
# or policy rows are changed to exercise the exact half-open interval.
    def test_sql_rollover_increase_then_unlock_without_changing_the_system_clock(self):
        f,a=self.f,self.a
        apply(f,a,'10')
        d,k=self.payment('7.99')
        f.api(BASE+'/confirm',a,d,k)
        sent=f.api(ROOT+'/usage',a)['items'][0]
        raise_at=apply(f,a,'12')['starts']
        unlock=apply(f,a,action='lock',days=2)['ends']
        with closing(sqlite3.connect('file:'+str(f.db)+'?mode=ro',uri=True)) as db:
            def at(t):
                db.create_function('unixepoch',0,lambda:t)
                return db.execute("""SELECT room,EXISTS(SELECT 1 FROM outbound_latest WHERE uid=?1 AND asset='ALL' AND ends>unixepoch())
                    FROM outbound_room WHERE uid=?1 AND asset='USDT'""",(self.uid,)).fetchone()
            expires=sent['at']+86400
            self.assertEqual(at(expires-1),(201000000,1))
            self.assertEqual(at(expires),((12 if expires==raise_at else 10)*10**8,1))
            self.assertEqual(at(raise_at),(1200000000,1))
            self.assertEqual(at(unlock-1),(1200000000,1))
            self.assertEqual(at(unlock),(1200000000,0))
        self.check(3,1)

    def test_cross_channel_competition_and_sql_guard_under_old_writer(self):
        f,a=self.f,self.a
        seller,uid=self.merchant('卖单并发测试')
        self.ad(seller,'7')
        apply(f,seller,'8')
        d,k=self.payment('6',seller)
        offer=self.preview(a,'5')
        with second_service(f) as peer,ThreadPoolExecutor(2) as pool:
            gate=Barrier(2)
            def buy():
                gate.wait(10)
                return self.place(a,offer,want=(200,409,422))
            def pay():
                gate.wait(10)
                return peer.api(BASE+'/confirm',seller,d,k,want=(200,422))
            attempts=[pool.submit(fn) for fn in (buy,pay)]
            replies=[x.result() for x in attempts]
        self.assertEqual(sum('id' in r for r in replies),1)
        s=summary(f,seller)
        self.assertIn((s['held'],s['settled'],s['remaining']),[('5','0','3'),('0','6','2')])
        with closing(sqlite3.connect(f.db)) as db:
            with self.assertRaisesRegex(sqlite3.IntegrityError,'outbound policy'):
                db.execute("""INSERT INTO outbound_events(uid,asset,quantity,kind,ref,phase,at)
                     VALUES(?,'USDT',400000000,'pay','over-limit','settled',unixepoch())""",(uid,))
            db.rollback()
            with self.assertRaisesRegex(sqlite3.IntegrityError,'migration closed'):
                db.execute("""INSERT INTO outbound_events(uid,asset,quantity,kind,ref,phase,at,legacy)
                     VALUES(?,'USDT',400000000,'pay','over-limit','settled',unixepoch(),1)""",(uid,))
            db.rollback()
        self.check(1,1)
