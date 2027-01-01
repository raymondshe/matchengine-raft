"""Active order limits at the shared wallet, book and authenticated command boundary."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import sqlite3
from threading import Barrier
import uuid

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_spot_conditions import leg
from test_spot_order_lists import pending


def counts(orders, algo=0, lists=0):
    return dict(orders=orders, algo=algo, lists=lists)


def rules(f, admin, maximum, *, scope="spot", symbol="ETH", **kwargs):
    path = f"/orders/limits/admin?scope={scope}&symbol={symbol}"
    current = f.api(path, admin)["rule"]
    rev = kwargs.pop("expectedRevision", current["revision"])
    return f.cmd(admin, "set_order_limits", scope=scope, symbol=symbol, maximum=maximum,
                 expectedRevision=rev, reason="逐账户测试额度", **kwargs)


def snapshot(f, t, wallet="spot", symbol="ETH", **params):
    suffix = "".join("&"+k+"="+str(v) for k, v in params.items())
    return f.api(f"/orders/limits?wallet={wallet}&symbol={symbol}"+suffix, t)


class OrderLimits(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a,self.owner,_=self.user("quota-owner")
        self.credit(self.a,3000)
        self.move(self.a,"spot",1800)
        self.move(self.a,"futures",1000)

    def tearDown(self):
        report=self.f.api("/orders/limits/audit",self.admin)
        self.assertEqual(report["mismatches"],0,report)
        super().tearDown()

    def peer(self,name,native=False):
        t,uid,_=self.user(name)
        self.credit(t,2 if native else 2000,native=native)
        if native:self.move(t,"spot",2,"ETH")
        else:
            self.move(t,"spot",1000)
            self.move(t,"futures",1000)
        return t,uid

    def test_private_headroom_shared_with_market_admin_and_original_receipt(self):
        f=self.f;a=self.a
        p=snapshot(f,a)
        self.assertEqual((p["owner"],p["rule"]["maximum"],p["available"]),(self.owner,counts(200,5,20),counts(200,5,20)))
        path="/orders/limits/admin?scope=spot&symbol=ETH"
        for role in (a,self.support):
            f.api(path,role,want=403)
            f.api("/orders/limits/audit",role,want=403)
            f.cmd(role,"set_order_limits",scope="spot",symbol="ETH",expectedRevision="0",maximum=counts(1),reason="无权限",want=403)
        f.api("/orders/limits?wallet=spot&symbol=ETH",a,device="b"*64,want=401)
        f.api("/orders/limits?wallet=spot&symbol=ETH",want=401)
        nonce=uuid.uuid4().hex
        first=rules(f,self.admin,counts(1,1,1),nonce=nonce)
        self.assertEqual(rules(f,self.admin,counts(1,1,1),nonce=nonce,expectedRevision="0"),first)
        rev=first["orderLimitRule"]["revision"]
        for v in ("0","55"):
            self.order(a,"buy",".01",1800,orderLimitRevision=v,want=409)
        for v in (1,"01","-1"):
            self.order(a,"buy",".01",1800,orderLimitRevision=v,want=422)
        for invalid in (counts(0),counts(2,3),counts(2,1,3),counts(2.5)):
            rules(f,self.admin,invalid,want=422)
        ticket=uuid.uuid4().hex
        row=self.order(a,"buy",".01",1800,orderLimitRevision=rev,nonce=ticket)
        self.assertEqual(row["orderCapacity"]["usedBefore"],counts(0))
        self.assertEqual(snapshot(f,a,id=row["id"])["receipt"],row["orderCapacity"])
        self.assertEqual(f.api("/orders/receipt?order="+row["id"],a)["detail"]["orderCapacity"],row["orderCapacity"])
        self.assertEqual(f.api("/orders/history",a)["items"][0]["orderCapacity"],row["orderCapacity"])
        other,_,_=self.user("quota-observer")
        f.api("/orders/limits?wallet=spot&symbol=ETH&id="+row["id"],other,want=404)
        self.assertEqual(snapshot(f,other)["used"],counts(0))
        self.assertEqual(snapshot(f,a,"spot","BTC")["used"],counts(0))
        self.assertEqual(snapshot(f,a,"margin")["wallet"],"margin:ETH")
        self.assertEqual(f.api("/market?venue=spot&wallet=margin&symbol=ETH")["rules"]["openOrderLimits"]["scope"],"margin")
        self.assertEqual(f.api(path+"&owner="+self.owner,self.admin)["account"]["used"],counts(1))
        for tif in ("IOC","FOK","GTC"):
            self.order(a,"buy",".01",1810,timeInForce=tif,orderLimitRevision=rev,want=422)
        self.assertEqual(self.wallet(a,"spot",field="held"),18)
        next_rule=rules(f,self.admin,counts(2,1,1))["orderLimitRule"]
        self.assertEqual(f.api("/market?venue=spot&symbol=ETH")["rules"]["openOrderLimits"],next_rule)
        self.assertEqual(self.order(a,"buy",".01",1800,orderLimitRevision=rev,nonce=ticket),row)
        page=f.api(path+"&limit=1",self.admin)
        self.assertEqual(page["history"][0]["previous"],rev)
        self.assertEqual(f.api(path+"&before="+page["next"],self.admin)["history"][0]["revision"],rev)
        f.api(path.replace("spot","margin")+"&before="+page["next"],self.admin,want=422)
        f.cmd(a,"cancel_order",id=row["id"])
        self.assertEqual(snapshot(f,a)["used"],counts(0))
        self.assertEqual(self.wallet(a,"spot",field="held"),0)

    def test_oto_oco_reservation_survives_partial_fill_then_exchanges_legs(self):
        f=self.f;a=self.a
        seller,_=self.peer("quota-seller",True)
        maker,_=self.peer("quota-bid")
        rules(f,self.admin,counts(2,1,1))
        follow=dict(venue="spot",wallet="spot",symbol="ETH",side="buy",type="limit",price="2000",quantity=".1",followUp=pending())
        f.cmd(a,"spot_order_list",want=422,**follow)
        self.assertEqual((self.wallet(a,"spot",field="held"),snapshot(f,a)["used"]),(0,counts(0)))
        rules(f,self.admin,counts(3,1,1))
        parent=f.cmd(a,"spot_order_list",**follow)
        self.assertEqual(parent["orderCapacity"]["additional"],counts(3,1,1))
        self.assertEqual(snapshot(f,a)["used"],counts(3,1,1))
        self.order(seller,"sell",".04",2000)
        self.assertEqual(snapshot(f,a)["used"],counts(3,1,1))
        f.stop();f.start()
        self.order(seller,"sell",".06",2000)
        self.assertEqual(snapshot(f,a)["used"],counts(2,1,1))
        # The child and its OCO sibling retain their places after a lower publication.
        rules(f,self.admin,counts(1,0,0))
        self.assertEqual(snapshot(f,a)["available"],counts(0))
        self.order(maker,"buy",".11",1890)
        self.order(seller,"sell",".01",1890)
        self.assertEqual(snapshot(f,a)["used"],counts(0))
        self.assertEqual(self.wallet(a,"spot","ETH","held"),0)
        r=self.order(a,"buy",".01",1800)
        self.assertEqual(r["orderCapacity"]["usedBefore"],counts(0))

    def test_atomic_condition_replacement_keeps_original_collateral_when_refused(self):
        f=self.f;a=self.a
        s,_=self.peer("risk-print",True)
        self.order(s,"sell",".01",2000);self.order(a,"buy",".01",2000)
        rules(f,self.admin,counts(3,1,0))
        def place(take,stop,**fields):
            return f.cmd(a,"spot_condition",symbol="ETH",wallet="spot",side="buy",quantity=".1",takeProfit=take,stopLoss=stop,**fields)
        stop=leg("limit",2100,2050)
        original=place(None,stop)
        self.assertEqual(snapshot(f,a)["used"],counts(1,1))
        self.assertEqual(self.wallet(a,"spot",field="held"),210)
        # Only the combination dimension would grow, the maker is a real book order.
        place(leg("maker",1940),stop,replace=original["id"],want=422)
        self.assertEqual(f.api("/spot/conditions?id="+original["id"],a)["items"][0]["state"],"armed")
        self.assertEqual((snapshot(f,a)["used"],self.wallet(a,"spot",field="held")),(counts(1,1),210))
        same=place(None,leg("limit",2110,2060),replace=original["id"])
        self.assertEqual(same["orderCapacity"]["additional"],counts(0))
        rules(f,self.admin,counts(3,1,1))
        combo=place(leg("maker",1940),stop,replace=same["id"])
        self.assertEqual((snapshot(f,a)["used"],combo["orderCapacity"]["additional"]),(counts(2,1,1),counts(1,0,1)))
        self.order(s,"sell",".04",1940)
        self.assertEqual(snapshot(f,a)["used"],counts(1,0,1))
        f.cmd(a,"cancel_order",id=combo["makerId"])
        self.assertEqual(snapshot(f,a)["used"],counts(0))

    def test_immediate_reduce_at_capacity_and_reserved_entry_protection(self):
        f=self.f;a=self.a
        s,_=self.peer("quota-short");buyer,_=self.peer("quota-close")
        market=dict(sym="SOL",venue="perp",leverage=3)
        args=dict(venue="perp",symbol="SOL",side="buy",type="limit",price="100",quantity="1",leverage=3,
                  entryExit=dict(workingType="mark",takeProfit="105",stopLoss="95"))
        rules(f,self.admin,counts(2,2),scope="futures",symbol="SOL")
        f.cmd(a,"perp_entry_order",**args,want=422)
        rules(f,self.admin,counts(3,2),scope="futures",symbol="SOL")
        row=f.cmd(a,"perp_entry_order",**args)
        self.assertEqual(snapshot(f,a,"futures","SOL")["used"],counts(3,2))
        self.order(s,"sell","1",100,**market)
        self.assertEqual(snapshot(f,a,"futures","SOL")["used"],counts(2,2))
        rules(f,self.admin,counts(1,0),scope="futures",symbol="SOL")
        lot=f.api("/positions/risk?symbol=SOLUSDT",a)["selected"]["id"]
        self.order(a,"sell",".1",100,**market,intent="close",contract=lot,want=422)
        self.order(buyer,"buy",".2",100,**market)
        close=self.order(a,"sell",".2",100,**market,intent="close",contract=lot,timeInForce="IOC")
        self.assertEqual((close["filled"],close["orderCapacity"]["additional"],close["orderCapacity"]["immediateClose"]),("0.2",counts(0),True))
        self.assertEqual(snapshot(f,a,"futures","SOL")["used"],counts(2,2))
        f.cmd(a,"cancel_entry_exit",id=row["id"])
        self.assertEqual(snapshot(f,a,"futures","SOL")["used"],counts(0))
        # Input normalization must agree with the book on the charged wallet.
        resting=self.order(a,"buy",".1",97,sym="SOL",venue=" perp ",leverage=3)
        self.assertEqual(resting["orderCapacity"]["wallet"],"futures")
        self.assertEqual(snapshot(f,a,"futures","SOL")["used"],counts(1))
        self.order(a,"buy",".1",98,sym="SOL",venue=" perp ",leverage=3,want=422)

    def test_pending_condition_transfers_quota_to_resting_child(self):
        f=self.f;a=self.a
        rules(f,self.admin,counts(2,1),scope="futures",symbol="SOL")
        args=dict(venue="perp",symbol="SOL",side="buy",type="limit",price="99",quantity="1",leverage=3,
                  workingType="mark",direction="above",triggerPrice="102")
        oid=f.cmd(a,"perp_conditional",**args)["id"]
        f.cmd(a,"perp_conditional",**args,want=422)
        self.assertEqual(snapshot(f,a,"futures","SOL")["used"],counts(1,1))
        self.assertEqual(self.wallet(a,"futures",field="held"),0)
        f.prices["SOL"]=102
        self.wait_for(lambda:snapshot(f,a,"futures","SOL")["used"]==counts(1))
        child=f.api("/perp/conditions?id="+oid,a)["items"][0]["child"]["id"]
        f.cmd(a,"cancel_order",id=child)
        self.assertEqual(snapshot(f,a,"futures","SOL")["used"],counts(0))

    def test_isolated_quota_failure_never_borrows_or_blocks_another_wallet(self):
        f=self.f;a=self.a
        self.move(a,"margin:ETH",100)
        self.credit(self.admin,500)
        f.cmd(self.admin,"fund_pool",quantity="500")
        rules(f,self.admin,counts(1),scope="margin")
        first=self.order(a,"buy",".02",1950,wallet=" margin ")
        self.assertEqual(first["orderCapacity"]["wallet"],"margin:ETH")
        p=snapshot(f,a,"margin")
        self.assertEqual((p["used"],p["available"]),(counts(1),counts(0)))
        auto=dict(wallet="margin",sideEffectType="MARGIN_BUY",autoRepayAtCancel=True)
        self.order(a,"buy",".06",1950,**auto,want=422)
        balance=lambda:self.me(a)["marginAccounts"]["ETH"]["assets"]["USDT"]["principal"]
        self.assertEqual((balance(),self.wallet(a,"margin:ETH",field="held")),("0",39))
        spot=self.order(a,"buy",".01",1800)
        self.assertEqual(spot["orderCapacity"]["scope"],"spot")
        self.assertEqual(snapshot(f,a,"margin:BTC","BTC")["used"],counts(0))
        f.cmd(a,"cancel_order",id=first["id"])
        lent=self.order(a,"buy",".06",1950,**auto)
        self.assertEqual((balance(),self.wallet(a,"margin:ETH",field="held")),("17",117))
        f.cmd(a,"cancel_order",id=lent["id"])
        # The returned 17 USDT covers accrued interest first if a clock second
        # elapsed. Reconcile the exact remaining principal with that loan event.
        repayment=next(r for r in f.api('/margin/history',a)['items'] if r['order']==lent['id'] and r['action']=='repay')
        self.assertEqual(Decimal(repayment['amount']),Decimal(17))
        self.assertEqual(Decimal(balance()),Decimal(17)-Decimal(repayment['principal']))
        self.assertEqual(Decimal(balance()),Decimal(repayment['interest']))
        self.assertEqual(snapshot(f,a,"margin")["used"],counts(0))

    def test_fixed_and_trailing_plan_replacements_preserve_existing_coverage(self):
        f=self.f;a=self.a
        short,_=self.peer("protect-short")
        args=dict(sym="SOL",venue="perp",leverage=3)
        self.order(a,"buy","1",100,**args)
        self.order(short,"sell","1",100,**args)
        lot=f.api("/positions/risk?symbol=SOLUSDT",a)["selected"]["id"]
        terms=dict(contract=lot,symbol="SOL",sizeMode="all",workingType="mark")
        stop=dict(trigger="95",execution="market")
        take=dict(trigger="105",execution="market")
        rules(f,self.admin,counts(2,1),scope="futures",symbol="SOL")
        base=f.cmd(a,"position_exit",**terms,stopLoss=stop)
        f.cmd(a,"position_exit",**terms,takeProfit=take,stopLoss=stop,replace=base["id"],want=422)
        f.cmd(a,"position_exit",**terms,strategy="trailing",callbackRate="2",expectedLatest=None,want=422)
        self.assertEqual(snapshot(f,a,"futures","SOL")["used"],counts(1,1))
        self.assertEqual(f.api("/positions/exits?id="+base["id"],a)["items"][0]["state"],"armed")
        rules(f,self.admin,counts(2,2),scope="futures",symbol="SOL")
        trailing=f.cmd(a,"position_exit",**terms,strategy="trailing",callbackRate="2",expectedLatest=None,followPosition=True)
        self.assertEqual(trailing["orderCapacity"]["additional"],counts(1,1))
        rules(f,self.admin,counts(1,0),scope="futures",symbol="SOL")
        revised=f.cmd(a,"position_exit",**terms,replace=base["id"],stopLoss={**stop,"trigger":"94"})
        self.assertEqual(revised["orderCapacity"]["additional"],counts(0))
        self.assertEqual(snapshot(f,a,"futures","SOL")["available"],counts(0))
        for r in (revised,trailing):f.cmd(a,"cancel_position_exit",id=r["id"])
        self.assertEqual(snapshot(f,a,"futures","SOL")["used"],counts(0))

    def test_last_slot_and_idempotent_retries_across_two_services(self):
        f=self.f;a=self.a
        rules(f,self.admin,counts(1))
        payload=dict(kind="order",venue="spot",symbol="ETH",side="buy",type="limit",price="1800",quantity=".01")
        with second_service(f) as peer:
            gate=Barrier(8)
            def submit(i):
                inst=(f,peer)[i%2]
                gate.wait()
                return inst.api("/command",a,payload,uuid.uuid4().hex,want=(200,422))
            with ThreadPoolExecutor(8) as pool:out=list(pool.map(submit,range(8)))
            winners=[r for r in out if "id" in r]
            self.assertEqual(len(winners),1,out)
            self.assertTrue(all("名额不足" in r["error"] for r in out if "error" in r))
            self.assertEqual(self.wallet(a,"spot",field="held"),18)
            peer.cmd(a,"cancel_order",id=winners[0]["id"])
            nonce=uuid.uuid4().hex;gate=Barrier(2)
            def again(inst):
                gate.wait();return inst.api("/command",a,payload,nonce)
            with ThreadPoolExecutor(2) as pool:
                both=list(pool.map(again,(f,peer)))
            self.assertEqual(both[0],both[1])
            self.assertEqual(snapshot(peer,a)["used"],counts(1))
        self.assertEqual(command(f,"audit-order-limits")["admissions"],2)

    def test_read_only_audit_detects_damage_to_a_copied_admission(self):
        f=self.f
        nonce=uuid.uuid4().hex
        self.order(self.a,"buy",".01",1800,nonce=nonce)
        copy=f.path/"copy.sqlite3"
        with closing(sqlite3.connect(f.db)) as src,closing(sqlite3.connect(copy)) as db:
            src.backup(db)
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute("DELETE FROM commands WHERE uid=? AND nonce=?",(self.owner,nonce))
            db.rollback()
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute("UPDATE commands SET result=json_set(result,'$.orderCapacity.additional.orders',7) WHERE uid=? AND nonce=?",(self.owner,nonce))
            db.rollback()
            trigger=db.execute("SELECT sql FROM sqlite_schema WHERE name='order_limit_keep_receipt'").fetchone()[0]
            db.execute("DROP TRIGGER order_limit_keep_receipt")
            db.execute("UPDATE commands SET result=json_set(result,'$.orderCapacity.additional.orders',7) WHERE uid=? AND nonce=?",(self.owner,nonce))
            db.execute(trigger);db.commit()
        self.assertIn("委托限额",command(f,"audit-order-limits",db=copy,ok=False))
