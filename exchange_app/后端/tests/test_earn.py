"""Exercise only disposable exchange servers, including two writers and actual deadline expiry."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
from fixture import BIN
import sqlite3
import subprocess
import time
import uuid

import test_trade_commissions as fees
from test_platform import PlatformCase
from test_c2c_incoming import second_service

YEAR=365*86400
SCALE=10**8

def terms(asset="USDT",cap="1000",personal="800",minutes=1440,bps=525):
    n=int(D(cap)*SCALE)*bps*minutes*60
    reserve=(n+10000*YEAR-1)//(10000*YEAR)
    return dict(asset=asset,cap=cap,personal=personal,bps=bps,minutes=minutes,budget=format(D(reserve)/SCALE,'f'))

def deposit(product,amount="100",account="funding",revision=1):
    return dict(product=product,account=account,amount=amount,revision=revision)

def key():
    return uuid.uuid4().hex

class Earn(PlatformCase):
    setUpClass=classmethod(lambda cls:None)
    def setUp(self):
        fees.TradingCommissions.setUp(self)
        self.a,self.uid,_=self.user('earn-user')
        self.credit(self.a,1000)
        self.credit(self.admin,100)

    def launch(self,**kw):
        return self.f.cmd(self.admin,"earn_publish",**terms(**kw))["product"]

    def integrity(self):
        report=self.f.api("/staff/ledger/audit",self.admin)
        self.assertEqual(report["mismatches"],0,report)
        self.f.cli("audit-wallets")
        self.f.cli("audit-support")
        return report["earnEvents"]

    def test_one_minute_deadline_restart_automatic_principal_and_remaining_budget(self):
        f=self.f
        p=self.launch(minutes=1,bps=800)
        r=f.cmd(self.a,'earn_subscribe',**deposit(p,'500'))
        self.assertEqual(self.wallet(self.a,"earn"),500)
        f.cmd(self.admin,"user_control",target=self.uid,field="frozen",value=True,reason="到期仍归还本金")
        deadline=r["ends"]
        f.stop()
        time.sleep(max(0,deadline+1-time.time()))
        f.start()
        with second_service(f):
            self.wait_for(lambda:not f.api('/earn',self.a)['products'])
            records=f.api('/earn/history?scope=platform&product='+p,self.admin)['items']
            self.assertEqual([e["state"] for e in records],['close','mature','subscribe','publish'])
            close,returned,_,launch=records
            expected=D(500*SCALE*800*(deadline-r['created'])//(YEAR*10000))/SCALE
            self.assertEqual((returned['through'],D(returned['reward'])),(deadline,expected))
            self.assertEqual(D(close['amount'])+expected,D(launch['amount']))
            self.assertEqual(self.wallet(self.a,"earn"),0)
            self.assertEqual(self.wallet(self.a,"spot"),500+expected)
            self.assertEqual(self.wallet(self.admin,"earn_budget"),0)
            self.assertEqual(self.wallet(self.admin),100-expected)
            self.assertEqual(self.integrity(),4)
        f.cmd(self.admin,"user_control",target=self.uid,field="frozen",value=False,reason="查看下期")
        other=self.launch()
        self.assertNotEqual(other,p)
        f.cmd(self.a,"earn_subscribe",**deposit(p),want=422)
        self.assertEqual(self.integrity(),5)

    def test_subscribe_collect_partial_and_full_redemption_and_exact_time(self):
        f=self.f
        p=self.launch()
        a=f.cmd(self.a,"earn_subscribe",**deposit(p,"789.12345678"))
        self.assertEqual(self.wallet(self.a),D("210.87654322"))
        self.assertEqual(self.wallet(self.a,"earn"),D("789.12345678"))
        self.assertEqual(f.api("/earn",self.a)["products"][0]["position"]["available"],"10.87654322")
        self.wait_for(lambda:f.api('/earn',self.a)['products'][0]['position']['pending']!='0')
        c=f.cmd(self.a,"earn_collect",product=p)
        self.assertGreater(D(c["reward"]),0)
        b=f.cmd(self.a,"earn_redeem",product=p,account="spot",amount="289.12345678")
        self.assertEqual(b["principalAfter"],"500")
        time.sleep(1.1)
        last=f.cmd(self.a,"earn_redeem",product=p,account="funding",amount="500")
        elapsed=78912345678*(b["created"]-a["created"])+500*SCALE*(last["created"]-b["created"])
        reward=D(elapsed*525//(YEAR*10000))/SCALE
        self.assertEqual(D(last["paidAfter"]),reward)
        self.assertEqual(self.wallet(self.a,"earn"),0)
        self.assertEqual(self.wallet(self.a,"spot"),D("289.12345678")+reward)
        self.assertEqual(self.wallet(self.a),D("710.87654322"))
        self.assertEqual(self.wallet(self.admin,"earn_budget")+reward,D(terms()['budget']))
        self.assertEqual(self.integrity(),5)
        f.cmd(self.a,"earn_collect",product=p,want=422)
        f.cmd(self.a,"earn_redeem",product=p,amount="0.00000001",account="funding",want=422)

    def test_budget_precommit_roles_stale_publish_and_gate(self):
        f=self.f
        for who in (self.a,self.agent):
            f.cmd(who,'earn_publish',want=403,**terms())
            f.api('/earn/history?scope=platform',who,want=403)
        f.api('/earn',want=401)
        f.api('/earn/history',want=401)
        f.api('/earn',self.agent,want=422)
        f.cmd(self.admin,'earn_publish',want=422,**terms(minutes=525600,bps=2000))
        for changes in [dict(asset='XLAN'),dict(personal='1001'),dict(cap='0.000000001'),dict(budget='0.00000001'),
                        dict(bps=0),dict(bps=2001),dict(minutes=0),dict(minutes=525601),dict(bps=52.5)]:
            f.cmd(self.admin,'earn_publish',want=422,**{**terms(),**changes})
        self.assertEqual(f.api('/earn',self.admin)['products'],[])
        self.assertEqual(self.wallet(self.admin),100)
        self.assertEqual(self.integrity(),0)
        p=self.launch()
        f.cmd(self.admin,'earn_publish',want=422,**terms())
        f.cmd(self.a,'earn_pause',product=p,revision=1,want=403)
        f.cmd(self.admin,'earn_subscribe',want=422,**deposit(p))
        f.cmd(self.a,'earn_subscribe',want=422,**deposit(p,'800.00000001'))
        f.cmd(self.a,'earn_subscribe',want=422,**deposit(p,account='earn_budget'))
        for account in ('earn','earn_budget'):
            self.move(self.a,account,1,want=422)
        f.cmd(self.a,'earn_subscribe',**deposit(p))
        self.move(self.a,"funding",10,source='earn',want=422)
        f.cmd(self.admin,'earn_pause',product=p,revision=1)
        f.cmd(self.a,'earn_subscribe',**deposit(p,revision=2),want=422)
        f.cmd(self.a,'earn_redeem',product=p,account='spot',amount='25')
        f.cmd(self.admin,'earn_resume',product=p,revision=1,want=422)
        f.cmd(self.admin,'earn_resume',product=p,revision=2)
        f.cmd(self.a,'earn_subscribe',**deposit(p,revision=1),want=422)
        f.cmd(self.a,'earn_subscribe',**deposit(p,'25','spot',revision=3))
        self.assertEqual(self.wallet(self.a,"earn"),100)
        f.cmd(self.admin,"user_control",target=self.uid,field="frozen",value=True,reason="活期限制")
        f.cmd(self.a,'earn_subscribe',**deposit(p,revision=3),want=403)
        f.cmd(self.a,'earn_redeem',product=p,amount='100',account='spot',want=403)
        f.cmd(self.a,'earn_collect',product=p,want=403)
        self.assertEqual(self.integrity(),6)

    def test_two_writers_serialize_quota_and_replay_exact_command(self):
        f=self.f
        other,_,_=self.user('earn-peer')
        self.credit(other,1000)
        p=self.launch()
        with second_service(f) as peer,ThreadPoolExecutor(6) as ex:
            one,two=key(),key()
            def subscribe(args):
                service,token,nonce=args
                return service.cmd(token,'earn_subscribe',nonce=nonce,want=(200,422),**deposit(p,'700'))
            replies=list(ex.map(subscribe,[(service,t,k) for t,k in [(self.a,one),(other,two)] for service in [f,peer,f]]))
            successful=[r for r in replies if 'id' in r]
            self.assertEqual(len(successful),3)
            self.assertEqual(len({r['id'] for r in successful}),1)
            t,k=(self.a,one) if 'id' in replies[0] else (other,two)
            f.cmd(t,'earn_subscribe',nonce=k,want=422,**deposit(p,'1'))
            self.assertEqual(f.api('/earn/history?request='+k,t)['items'],successful[:1])
            self.assertEqual(f.api('/earn',t)['products'][0]['remaining'],'300')
            nonce=key()
            def redeem(service):
                return service.cmd(t,'earn_redeem',product=p,account='funding',amount='700',nonce=nonce)
            refunds=list(ex.map(redeem,[f,peer,peer,f]))
            self.assertTrue(all(r==refunds[0] for r in refunds))
            self.assertEqual(self.wallet(t),1000)
            self.assertEqual(self.integrity(),3)
        f.stop()
        f.start()
        self.assertEqual(redeem(f),refunds[0])
        self.assertEqual(self.integrity(),3)

    def test_ownership_paging_support_and_asset_precision(self):
        f=self.f
        other,_,_=self.user("earn-other")
        self.credit(self.admin,1,native=True)
        self.credit(self.a,1,native=True)
        self.launch()
        p=self.launch(asset='ETH',cap='1',personal='1')
        initial=f.cmd(self.a,"earn_subscribe",**deposit(p,"0.00000001"))
        self.assertEqual((initial['asset'],self.wallet(self.a,'earn','ETH')),('ETH',D('.00000001')))
        for _ in range(21):
            f.cmd(self.a,'earn_subscribe',**deposit(p,'0.001'))
        first=f.api('/earn/history?asset=ETH&op=subscribe',self.a)
        more=f.api('/earn/history?before='+first['next'],self.a)
        self.assertEqual((len(first['items']),len(more['items']),more['next']),(20,2,None))
        self.assertEqual(more["items"][-1],initial)
        rid=initial["id"]
        self.assertEqual(f.api("/earn/history?id="+rid,other)["items"],[])
        self.assertEqual(f.api("/earn/history?scope=platform&uid="+self.uid+"&id="+rid,self.admin)["items"][0]['owner'],self.uid)
        f.api('/earn/history?uid='+self.uid,other,want=422)
        ref=dict(type='earn',id=rid)
        f.api('/tickets/receipt',other,ref,want=422)
        self.assertEqual(f.api('/tickets/records?type=earn&reference='+rid,self.a)['items'][0]['key'],ref)
        snap=f.api('/tickets/receipt',self.a,ref)['current']
        self.assertNotIn("principalAfter",snap)
        self.assertNotIn("paidAfter",snap)
        self.assertEqual(snap['amount'],'0.00000001')
        tid=f.cmd(self.a,'ticket',receipt=ref,body='请核对本次申购')['id']
        path='/tickets/'+tid+'/messages'
        self.assertIsNone(f.api(path,self.agent)['caseReceipt'])
        f.cmd(self.agent,'claim_ticket',id=tid)
        self.assertEqual(f.api(path,self.agent)['caseReceipt']['initial'],snap)
        self.assertEqual(self.integrity(),24)

    def test_failure_rolls_back_and_modified_receipts_or_carry_are_detected(self):
        f=self.f
        p=self.launch()
        with closing(sqlite3.connect(f.db)) as db,db:
            db.execute("""CREATE TRIGGER fail_earn_insert BEFORE INSERT ON earn_events WHEN NEW.op='subscribe'
            BEGIN SELECT RAISE(ABORT,'deliberate rollback'); END""")
        nonce=key()
        f.cmd(self.a,'earn_subscribe',**deposit(p),nonce=nonce,want=500)
        self.assertEqual(self.wallet(self.a),1000)
        self.assertEqual(f.api('/earn/history',self.a)['items'],[])
        self.assertEqual(self.integrity(),1)
        with closing(sqlite3.connect(f.db)) as db,db: db.execute("DROP TRIGGER fail_earn_insert")
        f.cmd(self.a,'earn_subscribe',**deposit(p),nonce=nonce)
        self.assertEqual(self.integrity(),2)
        f.stop()
        for i,sql in enumerate(["UPDATE earn_products SET principal=0","UPDATE earn_events SET carry=carry+1 WHERE op='subscribe'",
                  "UPDATE earn_positions SET due=due-1","UPDATE earn_products SET personal=personal-1",
                  "UPDATE earn_products SET bps=bps+1","UPDATE movements SET reason='test' WHERE wallet='earn'",
                  "DELETE FROM audit WHERE action='earn_publish'","DROP TABLE earn_positions"]):
            copy=f.path/f"bad-{i}.db"
            with closing(sqlite3.connect(f.db)) as live,closing(sqlite3.connect(copy)) as db,db:
                live.backup(db)
                db.execute(sql)
            failed=subprocess.run([str(BIN),"audit-wallets"],env={**f.env,'EXCHANGE_DB':str(copy)},capture_output=True)
            self.assertNotEqual(failed.returncode,0,sql)
            self.assertIn(b'"mismatches"',failed.stdout,sql)
        f.start()
        self.assertEqual(self.integrity(),2)
