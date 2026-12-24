"""Per-fill funding of OPO/OPOCO through the real wallet, matching and statement APIs."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import sqlite3
import uuid

import test_spot_order_lists as lists


class Proceeds(lists.ListFixture):
    def place(self, **options):
        return self.submit(self.body(lists.pending("proceeds"), **options))["id"]

    def fee(self, ppm=1300):
        return self.f.cmd(self.admin, "set_trade_fees", venue="spot", symbol="ETH", makerPpm=ppm,
                          takerPpm=ppm, expected="0", reason="验证实际锁定")["revision"]

    def evidence(self, oid, index=0):
        with closing(sqlite3.connect(self.f.db)) as db:
            fill, move = db.execute("SELECT fill,movement FROM spot_proceeds_fills WHERE working_id=? ORDER BY fill", (oid,)).fetchall()[index]
        receipt = self.f.api(f"/spot/settlements/receipt?order={oid}&fill={fill}", self.a)
        if move is not None:
            self.assertEqual(self.f.api("/spot/settlements/receipt?movement="+str(move), self.a), receipt)
            self.f.api("/spot/settlements/receipt?movement="+str(move), self.c, want=422)
        return receipt

    def test_partial_locked_until_stop_fill_restart_step_dust_and_immutable_request(self):
        rev = self.fee()
        body, nonce = self.body(lists.pending("proceeds"), feeRevision=rev), uuid.uuid4().hex
        ack = self.submit(body, nonce)
        oid = ack["id"]
        self.order(self.b,"sell",".04",2000)
        self.assertEqual(self.item(oid)["proceeds"]["held"], "0.039948")
        self.assertEqual(self.wallet(self.a,"spot","ETH"), 0)
        self.move(self.a,"funding",".0001","ETH","spot",want=422)
        r = self.evidence(oid)
        self.assertEqual((r["proceeds"]["feeFromProceeds"],r["proceeds"]["locked"],r["incoming"]["available"]),("0.000052","0.039948","0"))
        self.f.stop()
        self.f.start()
        self.order(self.b,"sell",".06",2000)
        item=self.item(oid)
        self.assertEqual((item["state"],item["actual"],item["proceeds"]["returned"]),("armed","0.0998","0.00007"))
        self.assertEqual(self.wallet(self.a,"spot","ETH","held"),Decimal(".0998"))
        self.assertEqual(self.wallet(self.a,"spot","ETH"),Decimal(".00007"))
        self.order(self.c,"buy",".1098",1890)
        self.order(self.b,"sell",".01",1890)
        self.assertEqual(self.item(oid)["child"]["filled"],"0.0998")
        self.assertEqual(self.wallet(self.a,"spot","ETH","held"),0)
        self.assertEqual(self.submit(body,nonce),ack)
        self.assertEqual(self.f.api("/orders/receipt",self.a,body,nonce)["item"],ack)
        self.f.api("/spot/order-lists?id="+oid,self.c,want=404)
        self.assertEqual(self.f.api("/spot/order-lists?scope=platform&id="+oid,self.admin)["items"][0],self.item(oid))
        self.audit_lists(1)

    def test_commission_from_existing_free_balance_and_receipt_funding(self):
        self.credit(self.a, ".001", native=True)
        self.move(self.a,"spot",".001","ETH")
        oid=self.place(feeRevision=self.fee())
        self.order(self.b,"sell",".1",2000)
        r=self.evidence(oid)
        self.assertEqual((r["proceeds"]["feeFromBalance"],r["proceeds"]["locked"]),("0.00013","0.1"))
        self.assertEqual(self.item(oid)["actual"],"0.1")
        self.assertEqual(self.wallet(self.a,"spot","ETH"),Decimal(".00087"))
        self.audit_lists(1)

    def test_batch_quote_and_posted_receipt_return_both_assets_after_an_intervening_fill(self):
        oid=self.place()
        self.order(self.b,"sell",".04",2000)
        scope=dict(wallet="spot",symbol="ETH",side="buy",category="orders")
        quote=self.f.api("/orders/cancel-all/quote",self.a,scope)
        self.assertEqual((quote["orders"],quote["conditions"],quote["count"]),(1,0,1))
        self.assertEqual({a["asset"]:a["reserved"] for a in quote["assets"]},{"ETH":"0.04","USDT":"120"})
        self.order(self.b,"sell",".01",2000)
        nonce=uuid.uuid4().hex
        batch=self.f.cmd(self.a,"cancel_all_orders",nonce=nonce,authorization=quote["authorization"])
        self.assertEqual(self.f.cmd(self.a,"cancel_all_orders",nonce=nonce,authorization=quote["authorization"]),batch)
        self.assertEqual({a["asset"]:a["available"] for a in batch["result"]["assets"]},{"ETH":"0.05","USDT":"100"})
        history=self.f.api("/orders/cancel-all/"+batch["id"],self.a)
        ret=history["items"][0]["proceedsReturn"]
        self.assertEqual((ret["asset"],ret["amount"]),( "ETH","0.05"))
        movements=self.f.api("/wallets/history?wallet=spot&asset=ETH",self.a)["items"]
        self.assertEqual(next(m for m in movements if m["seq"]==ret["movement"])["proceedsOrder"],oid)
        self.assertEqual(sum(m.get("spotDelivery",False) for m in movements if m["reason"]=="组合委托锁定成交所得"),2)
        self.assertEqual(self.wallet(self.a,"spot","ETH"),Decimal(".05"))
        self.assertEqual(self.item(oid)["proceeds"]["releaseMovement"],ret["movement"])
        self.assertEqual(self.f.api("/orders/cancel-all/"+batch["id"]+"/audit",self.admin)["mismatches"],0)
        self.audit_lists(1)

    def test_two_orders_freeze_and_zero_proceeds(self):
        first=self.place()
        second=self.place()
        self.order(self.b,"sell",".04",2000)
        self.assertEqual(self.item(second)["proceeds"]["held"],"0")
        self.f.cmd(self.admin,"user_control",target=self.owner,field="frozen",value=True,reason="隔离冻结")
        a,b=self.item(first),self.item(second)
        self.assertEqual((a["activation"],a["proceeds"]["returned"],b["proceeds"]["releaseMovement"]),("cancelled","0.04",None))
        self.assertEqual(self.wallet(self.a,"spot","ETH"),Decimal(".04"))
        self.audit_lists(2)

    def test_ioc_and_fok_release_partial_or_rollback_and_reject_invalid_legs(self):
        self.order(self.b,"sell",".04",2000)
        fok=self.place(timeInForce="FOK")
        self.assertEqual(self.item(fok)["proceeds"]["secured"],"0")
        ioc=self.place(timeInForce="IOC")
        self.assertEqual(self.item(ioc)["proceeds"]["returned"],"0.04")
        self.assertEqual(self.wallet(self.a,"spot","ETH"),Decimal(".04"))
        for bad in (self.body(lists.pending("proceeds",quantity=".01")),self.body(lists.pending("proceeds"),side="sell"),
                    self.body(lists.pending("proceeds"),wallet="margin")):
            self.submit(bad,want=422)
        self.audit_lists(2)

    def test_child_rejection_releases_every_fill_and_never_uses_other_order_hold(self):
        self.order(self.b,"sell",".1",1800)
        failed=self.place()
        row=self.item(failed)
        self.assertEqual((row["state"],row["proceeds"]["assigned"],row["proceeds"]["returned"]),("rejected","0","0.1"))
        remain=self.place()
        self.order(self.b,"sell",".01",2000)
        self.assertEqual(self.item(remain)["proceeds"]["held"],"0.01")
        self.assertEqual(self.wallet(self.a,"spot","ETH"),Decimal(".1"))
        self.audit_lists(2)

    def test_zero_after_fee_and_corrupt_allocation_detection(self):
        oid=self.place(feeRevision=self.fee(1_000_000))
        self.order(self.b,"sell",".1",2000)
        row=self.item(oid)
        self.assertEqual((row["state"],row["actual"],row["proceeds"]["secured"],row["proceeds"]["releaseMovement"]),("rejected","0","0",None))
        self.assertIsNone(self.evidence(oid)["proceeds"]["movement"])
        self.audit_lists(1)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute("UPDATE spot_proceeds_fills SET income_fee=income_fee-1 WHERE working_id=?",(oid,))
        self.assertGreater(self.f.api("/fees/audit",self.admin)["orderLists"]["mismatches"],0)

    def test_single_stop_size_filter_runs_after_final_fill_and_refunds(self):
        follow=lists.pending("proceeds",takeProfit=None,stopLoss=lists.leg("limit",900,1000,"IOC"))
        oid=self.submit(self.body(follow,quantity=".003"))["id"]
        self.order(self.b,"sell",".003",2000)
        r=self.item(oid)
        self.assertEqual((r["activation"],r["proceeds"]["returned"],r["actual"]),("rejected","0.003","0.003"))
        self.assertIn("5 USDT",r["reason"])
        self.audit_lists(1)

    def test_bnb_received_fees_and_third_asset_discount(self):
        from native_fixture import NativeFixture
        self.node=NativeFixture(self.f)
        self.addCleanup(self.node.close)
        from test_bnb_fees import BnbFees
        for actor in (self.a,self.b):
            BnbFees.bnb(self,actor)
        BnbFees.setting(self,self.a)
        self.wait_for(lambda: all((self.f.api("/market?venue=spot&symbol="+symbol)["mark"] or {}).get("fresh") for symbol in ("ETH","BNB")))
        eth=self.place(feeRevision=self.fee(1000))
        self.order(self.b,"sell",".1",2000)
        e=self.evidence(eth)
        self.assertEqual((e["proceeds"]["locked"],e["bnbDiscount"]["state"],e["incoming"]["fee"]),("0.1","applied","0"))
        rev=self.f.cmd(self.admin,"set_trade_fees",venue="spot",symbol="BNB",makerPpm=1000,takerPpm=1000,expected="0")["revision"]
        follow=lists.pending("proceeds",takeProfit=None,stopLoss=lists.leg("limit",500,550,"IOC"))
        oid=self.submit(self.body(follow,symbol="BNB",price="600",quantity=".1",feeRevision=rev))["id"]
        self.order(self.b,"sell",".1",600,sym="BNB")
        r=self.evidence(oid)
        self.assertEqual((r["proceeds"]["locked"],r["proceeds"]["feeFromProceeds"],r["proceeds"]["feeFromBalance"]),("0.099925","0.000075","0"))
        self.assertEqual(self.item(oid)["actual"],"0.099")
        self.audit_lists(2)

    def test_same_nonce_cancel_from_two_workers_and_self_trade_prevention_release_once(self):
        oid=self.place()
        self.order(self.b,"sell",".04",2000)
        nonce=uuid.uuid4().hex
        cancel=dict(kind="cancel_spot_list",id=oid,expected="waiting",expectedPlan=None)
        with lists.second_service(self.f) as other, ThreadPoolExecutor(max_workers=2) as pool:
            calls=[pool.submit(instance.api,"/command",self.a,cancel,nonce) for instance in (self.f,other)]
            self.assertEqual(calls[0].result(),calls[1].result())
        self.assertEqual(self.wallet(self.a,"spot","ETH"),Decimal(".04"))
        next_order=self.place()
        self.order(self.b,"sell",".02",2000)
        self.order(self.a,"sell",".03",2000,selfTradePreventionMode="EXPIRE_MAKER")
        self.assertEqual(self.item(next_order)["proceeds"]["returned"],"0.02")
        self.audit_lists(2)
