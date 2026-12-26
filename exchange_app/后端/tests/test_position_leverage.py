"""Existing USDT positions, guarded changes in both directions, paired settlement and recovery."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
import sqlite3
import uuid
from urllib.parse import urlencode

from test_platform import PlatformCase
from test_c2c_incoming import second_service
import test_position_margin as margin

BASE = "/positions/leverage"


def plan(f, who, lot, target, release=False, want=200):
    return f.api(BASE+"?"+urlencode(dict(contract=lot,target=target,release=str(release).lower())),who,want=want)


def action(q):
    p=q["proposal"]
    return dict(contract=q["contract"],target=p["target"],release=p["release"],quote=p["quote"],expiresMs=p["expiresMs"])


class LeverageChanges(PlatformCase):
    sandbox=True
    user_with_funds=margin.PositionMargin.user_with_funds
    deal=margin.PositionMargin.deal
    quote=margin.PositionMargin.quote
    submit=margin.PositionMargin.submit
    put_mark=margin.PositionMargin.put_mark

    def commit(self,who,q,**kw):
        return self.f.cmd(who,"position_leverage",**{**action(q),**kw})

    def history(self,who,want=200,**terms):
        return self.f.api(BASE+"/history?"+urlencode(terms),who,want=want)

    def count(self):
        report=self.f.api("/staff/ledger/audit",self.admin)
        self.assertEqual(report["mismatches"],0,report)
        return report["leverageAdjustments"]

    def test_lower_increase_keep_or_refund_and_customer_statement(self):
        f=self.f
        a,aid,b,_,lot=self.deal()
        before=self.count()
        q=plan(f,a,lot,5)
        self.assertEqual((q["leverage"],q["initial"],q["proposal"]["initial"]),(10,"300","600"))
        self.assertEqual((q["proposal"]["direction"],q["proposal"]["amount"]),("add","300"))
        self.assertIsNone(plan(f,a,lot,1)["proposal"]["quote"])
        plan(f,a,lot,3,True,want=422)
        plan(f,a,lot,7,want=422)
        plan(f,a,lot,10,want=422)
        self.commit(a,q,release=True,want=422)
        self.commit(a,q,target=3,want=422)
        self.commit(a,q,expiresMs=q["proposal"]["expiresMs"]-1,want=422)
        self.commit(b,q,want=422)
        nonce=uuid.uuid4().hex
        c1=self.commit(a,q,nonce=nonce)
        self.assertEqual(self.commit(a,q,nonce=nonce),c1)
        self.commit(a,q,want=422)
        self.assertLess(D(c1["triggerAfter"]),D(c1["triggerBefore"]))
        self.assertEqual(self.wallet(a,"futures"),300)
        self.assertEqual(self.wallet(a,"futures",field="held"),600)
        self.assertEqual(self.quote(b,lot)["leverage"],5)
        self.assertEqual(self.quote(b,lot)["margin"],"600")
        proof=dict(contract=lot,quote=q["proposal"]["quote"])
        self.assertEqual(f.api(BASE+"/receipt",a,proof)["item"],c1)
        self.assertIsNone(f.api(BASE+"/receipt",b,proof)["item"])
        release=plan(f,a,lot,10,True)
        keep=plan(f,a,lot,10)
        c2=self.commit(a,keep)
        self.assertEqual((c2["amount"],c2["direction"],c2["movement"]),("0","keep",None))
        self.assertEqual(self.quote(a,lot)["maxRemove"],"300")
        self.assertEqual(self.wallet(a,"futures"),300)
        self.commit(a,plan(f,a,lot,5))
        self.commit(a,release,want=422)
        c3=self.commit(a,plan(f,a,lot,10,True))
        self.assertEqual((c3["direction"],c3["amount"]),("remove","300"))
        self.assertEqual(c3["triggerAfter"],c1["triggerBefore"])
        self.assertEqual(self.wallet(a,"futures"),600)
        self.assertEqual(self.count(),before+4)
        page=self.history(a,contract=lot,limit=2)
        self.assertEqual(page["items"][0],c3)
        self.assertEqual(self.history(a,contract=lot,before=page["next"])["items"],[c2,c1])
        self.assertEqual(self.history(b,contract=lot)["items"],[])
        self.assertEqual(self.history(self.admin,scope="platform",contract=lot)["items"][0],c3)
        self.history(self.support,scope="platform",want=403)
        self.history(a,scope="platform",want=403)
        ref=dict(id=c3["id"],type="position_leverage")
        f.api("/tickets/receipt",b,ref,want=422)
        card=f.api("/tickets/receipt",a,ref)["current"]
        self.assertNotIn("freeAfter",card)
        self.assertEqual(card["target"],10)
        self.assertEqual(f.api("/tickets/records?type=position_leverage",a)["items"][0]["key"],ref)
        f.cmd(a,"ticket",receipt=ref,body="请核对调杠杆后退回的保证金")
        f.cli("audit-support")
        f.stop()
        f.start()
        self.assertEqual(self.commit(a,q,nonce=nonce),c1)
        self.assertEqual(self.quote(a,lot)["leverage"],10)
        self.assertEqual(next(r["leverage"] for r in self.me(a)["contracts"] if r["id"]==lot),10)
        self.assertEqual(self.count(),before+4)

    def test_cash_mark_quantity_and_peer_change_invalidate_prior_authorizations(self):
        f=self.f
        a,uid,b,_,lot=self.deal()
        other,_=self.user_with_funds("irrelevant")
        plan(f,other,lot,5,want=422)
        q=plan(f,a,lot,5)
        self.move(a,"funding",1,source="futures")
        self.commit(a,q,want=422)
        q=plan(f,a,lot,5)
        self.commit(b,plan(f,b,lot,10,True))
        self.commit(a,q,want=422)
        old=plan(f,a,lot,5)
        self.put_mark("BTC",59000)
        try:
            self.commit(a,old,want=422)
            preview=plan(f,a,lot,5)
            # 590 current requirement and 50 unrealized loss. Old posted margin is 300.
            self.assertEqual(preview["proposal"]["amount"],"340")
            manual=self.quote(a,lot,"add","1")
            self.commit(a,preview)
            self.submit(a,lot,manual,want=422)
            q=plan(f,a,lot,10,True)
            self.order(other,"buy",".01",59000,sym="BTC",venue="perp",leverage=5)
            self.order(a,"sell",".01",59000,sym="BTC",venue="perp",contract=lot,intent="close")
            self.commit(a,q,want=422)
            self.assertEqual(self.quote(a,lot)["leverage"],5)
            self.assertEqual(self.quote(a,lot)["quantity"],"0.04")
            peer_lots=[x for x in self.me(b)["contracts"] if x["state"]=="open"]
            self.assertEqual([r["leverage"] for r in peer_lots],[10,10])
            f.cmd(self.admin,"user_control",target=uid,field="frozen",value=True,reason="调杠杆冻结检查")
            plan(f,a,lot,10,want=403)
            self.commit(a,q,want=403)
        finally:
            self.put_mark("BTC",60000)
        self.count()

    def test_two_writers_one_change_and_rollback_on_missing_receipt(self):
        f=self.f
        a,_,b,_,lot=self.deal()
        q=plan(f,b,lot,10,True)
        n=uuid.uuid4().hex
        def write(api):
            return api.cmd(b,"position_leverage",**action(q),nonce=n)
        with closing(sqlite3.connect(f.db)) as db,db:
            db.execute("CREATE TRIGGER reject_change BEFORE INSERT ON position_leverage_changes BEGIN SELECT RAISE(ABORT,'blocked proof'); END")
        self.commit(b,q,nonce=n,want=500)
        self.assertEqual(self.quote(b,lot)["leverage"],5)
        self.assertEqual(self.wallet(b,"futures"),300)
        with closing(sqlite3.connect(f.db)) as db,db: db.execute("DROP TRIGGER reject_change")
        with second_service(f) as peer, ThreadPoolExecutor(4) as pool:
            results=list(pool.map(write,[peer,f,peer,f]))
        self.assertTrue(all(r==results[0] for r in results))
        self.assertEqual(self.wallet(b,"futures"),600)
        self.assertEqual(len(self.history(b,contract=lot)["items"]),1)
        self.assertEqual(self.quote(a,lot)["leverage"],10)
        self.count()


class LeverageIntegrity(PlatformCase):
    """Each destructive-fixture check owns a separate ledger."""
    sandbox=True
    commit=LeverageChanges.commit
    count=LeverageChanges.count
    deal=LeverageChanges.deal
    quote=LeverageChanges.quote
    user_with_funds=LeverageChanges.user_with_funds
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        from fixture import Instance
        self.f=Instance(sandbox=True).__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.admin=self.f.api("/login",data=self.f.staff["平台管理员"])["token"]

    def test_expired_authority_and_unposted_change_are_detected(self):
        a,_,_,_,lot=self.deal()
        q=plan(self.f,a,lot,5)
        self.commit(a,q,expiresMs=q["serverMs"]-1,want=422)
        self.commit(a,q,expiresMs=q["serverMs"]+300000,want=422)
        result=self.commit(a,q)
        self.assertEqual(self.count(),1)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute("UPDATE position_leverage_changes SET target=3 WHERE ref=?",(result["id"],))
            # Preserve every wallet balance and journal amount, but disconnect a receipt from its leg.
            db.execute("UPDATE movements SET ref='wrong-reference' WHERE seq=?",(result["movement"],))
        report=self.f.api("/staff/ledger/audit",self.admin)
        self.assertGreater(report["mismatches"],0)
        self.assertTrue(any("杠杆" in row["issue"] for row in report["issues"]))

    def test_retained_close_and_partial_take_profit_use_the_adjusted_margin(self):
        f=self.f
        a,_,b,_,lot=self.deal("ETH",".2","2000")
        maker,_=self.user_with_funds("leverage-take-profit")
        close=self.order(a,"sell",".05",2100,sym="ETH",venue="perp",intent="close",contract=lot)["id"]
        f.cmd(a,"position_exit",symbol="ETH",contract=lot,workingType="mark",sizeMode="all",
              takeProfit=dict(trigger="2050",execution="limit",price="2040",timeInForce="IOC"),
              stopLoss=dict(trigger="1900",execution="market"))
        self.order(maker,"buy",".15",2040,sym="ETH",venue="perp",leverage=5)
        r=self.commit(a,plan(f,a,lot,5))
        self.assertEqual((r["marginBefore"],r["marginAfter"]),("40","80"))
        path="/positions/risk?symbol=ETHUSDT&selected="+lot
        self.assertEqual(f.api(path,a)["selected"]["pendingClose"],"0.05")
        f.prices["ETH"]=2050
        self.wait_for(lambda:f.api(path,a)["exitPlan"]["state"]=="triggered",32)
        data=f.api(path,a)
        self.assertEqual(data["exitPlan"]["order"]["filled"],"0.15")
        self.assertEqual((data["selected"]["margin"],data["selected"]["closeable"]),("20","0"))
        self.assertEqual(self.quote(a,lot)["leverage"],5)
        self.assertEqual(next(o for o in self.me(a)["orders"] if o["id"]==close)["state"],"open")
        self.assertEqual(self.count(),1)
        f.cli("audit-perp-closes")
        f.cli("audit-exit-coverage")

    def test_price_just_past_original_liquidation_level_no_longer_closes_lower_leverage(self):
        a,_,b,_,lot=self.deal("SOL",1,100)
        current=self.commit(a,plan(self.f,a,lot,5))
        self.assertTrue(D(current["triggerBefore"])>89>D(current["triggerAfter"]))
        self.f.prices["SOL"]=89
        path="/positions/risk?symbol=SOLUSDT&selected="+lot
        self.wait_for(lambda:self.quote(a,lot)["mark"]["price"]=="89",30)
        self.assertEqual(self.f.api(path,a)["count"],1)
        # At 89, remaining equity is 9, leaving 0.1 above a 10x requirement of 8.9.
        self.assertEqual(plan(self.f,a,lot,10,True)["proposal"]["amount"],"0.1")
        self.f.prices["SOL"]=88
        self.wait_for(lambda:self.quote(a,lot)["mark"]["price"]=="88",30)
        self.assertEqual(plan(self.f,a,lot,10)["proposal"]["amount"],"0.8")
        blocked=plan(self.f,a,lot,10,True,want=422)
        self.assertIn("取回",blocked["error"])
        self.f.prices["SOL"]=79
        self.wait_for(lambda:self.f.api("/positions/risk?symbol=SOLUSDT",a)["count"]==0,30)
        self.assertEqual(self.wallet(a,"futures",field="held"),0)
        self.assertEqual(self.wallet(b,"futures",field="held"),0)
        self.assertEqual(self.count(),1)
        self.f.cli("audit-insurance")
