"""Actual venue prints, snapshot pagination, and authenticated execution-price provenance."""
from contextlib import closing
from decimal import Decimal
import json
import sqlite3
import time
import uuid
from urllib.parse import urlencode

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service


def profile(f, start, end, rows=24, source="venue-spot", symbol="ETHUSDT", cursor=None, want=200):
    params=dict(source=source,symbol=symbol,rows=rows,**{"from":start,"to":end})
    if cursor is not None:
        params["cursor"]=cursor
    return f.api("/klines/volume-profile?"+urlencode(params),want=want)


def origin(last, source="venue-spot", symbol="ETHUSDT", interval="1m"):
    step={"1s":1000,"1m":60000}[interval]
    return {"source":source,"symbol":symbol,"interval":interval,"openTime":last["atMs"]//step*step,
            "price":last["price"],"field":"execution",
            "execution":{k:last[k] for k in ("seq","atMs","precision")}}


class VolumeProfile(ExpressCase):
    def setUp(self):
        super().setUp()
        self.b,self.bid,_=self.user("分布买方")
        self.s,self.sid,_=self.user("分布卖方")
        self.credit(self.b,1000);self.move(self.b,"spot",1000)
        self.credit(self.s,1,native=True);self.move(self.s,"spot",1,"ETH")
        self.a=self.order(self.s,"sell",".02","1999.99")["id"]
        self.z=self.order(self.b,"buy",".02","1999.99")["id"]

    def current(self):
        t=int(time.time())
        return profile(self.f,(t-90)*1000,(t+1)*1000-1)

    def test_three_actual_prints_reconcile_quantities_notional_and_private_order_trace(self):
        f=self.f
        self.order(self.s,"sell",".03","2000.01");self.order(self.b,"buy",".03","2000.01")
        self.order(self.b,"buy",".02","1990.99");self.order(self.s,"sell",".02","1990.99")
        page=self.current()
        self.assertEqual((page["trades"],page["next"],page["cursor"]),(3,None,None))
        self.assertLessEqual(len(page["bands"]),24)
        for i,(base,quote) in enumerate([(".05","100.0001"),(".02","39.8198"),("0","0")]):
            self.assertEqual(sum(Decimal(b["base"][i]) for b in page["bands"]),Decimal(base))
            self.assertEqual(sum(Decimal(b["quote"][i]) for b in page["bands"]),Decimal(quote))
        self.assertNotIn(self.bid,json.dumps(page));self.assertNotIn(self.a,json.dumps(page))
        src=origin(min((b["last"] for b in page["bands"]),key=lambda p:Decimal(p["price"])))
        body=dict(kind="order",venue="spot",symbol="ETH",wallet="spot",side="buy",type="limit",
                  price=src["price"],quantity=".03",chartPrice=src)
        before=self.wallet(self.b,"spot")
        nonce=uuid.uuid4().hex
        placed=f.api("/command",self.b,body,nonce)
        self.assertEqual(f.api("/command",self.b,body,nonce),placed)
        self.assertEqual(placed["chartPrice"],src)
        self.assertEqual(self.wallet(self.b,"spot",field="held"),Decimal("59.7297"))
        self.order(self.s,"sell",".01",src["price"])
        f.cmd(self.b,"cancel_order",id=placed["id"])
        self.assertEqual(self.wallet(self.b,"spot"),before-Decimal("19.9099"))
        self.assertEqual(self.wallet(self.b,"spot",field="held"),0)
        f.stop();f.start()
        report=f.api("/orders/receipt?order="+placed["id"],self.b)
        self.assertEqual(report["detail"]["chartPrice"],src)
        self.assertEqual(report["detail"]["state"],"cancelled")
        self.assertNotEqual(report["items"][0]["seq"],src["execution"]["seq"])
        f.api("/orders/receipt?order="+placed["id"],self.s,want=422)
        desk=next(r for r in f.api("/staff/orders",self.admin) if r["id"]==placed["id"])
        self.assertEqual((desk["chart_trade"],desk["chart_trade_price"]),(src["execution"]["seq"],src["price"]))
        with closing(sqlite3.connect(f.db)) as db:
            for sql,param in [
                ("UPDATE fills SET price=price+1 WHERE seq=?",src["execution"]["seq"]),
                ("DELETE FROM fills WHERE seq=?",src["execution"]["seq"]),
                ("UPDATE order_chart_origins SET price=price+1 WHERE order_id=?",placed["id"]),
                ("DELETE FROM order_chart_origins WHERE order_id=?",placed["id"]),
                ("UPDATE order_chart_executions SET at_ms=at_ms+1 WHERE order_id=?",placed["id"]),
                ("DELETE FROM order_chart_executions WHERE order_id=?",placed["id"])
            ]:
                with self.assertRaises(sqlite3.IntegrityError):
                    db.execute(sql,(param,))
                db.rollback()

    def test_rejects_wrong_market_print_price_bucket_timestamp_or_missing_proof_before_moving_funds(self):
        f=self.f;src=origin(self.current()["bands"][0]["last"])
        proof=src["execution"]
        cash=self.wallet(self.b,"spot")
        for changed in [{**src,"source":"spot"},{**src,"field":"high"},{k:v for k,v in src.items() if k!="execution"},
            {**src,"openTime":src["openTime"]-60000},{**src,"price":"1999.98"},
            {**src,"execution":{**proof,"seq":"099"}},{**src,"execution":{**proof,"atMs":proof["atMs"]+1}},
            {**src,"execution":{**proof,"precision":"s"}}]:
            f.cmd(self.b,"order",venue="spot",wallet="spot",symbol="ETH",side="buy",type="limit",price=changed["price"],
                  quantity=".02",chartPrice=changed,want=422)
        self.assertEqual(self.wallet(self.b,"spot"),cash)
        self.assertEqual(self.wallet(self.b,"spot",field="held"),0)

    def test_paged_watermark_is_stable_across_nodes_and_subsecond_edges(self):
        f=self.f;start=1709251199000
        insert="INSERT INTO fills(buy,sell,venue,symbol,created,subsecond_ms,price,quantity,taker_side) VALUES(?,?,'spot','ETH',?,?,?,?,?)"
        with closing(sqlite3.connect(f.db)) as db,db:
            db.executemany(insert,[(self.z,self.a,start//1000,500,(190000+i%200)*1000000,10000,"buy" if i%2 else "sell") for i in range(2051)])
            db.execute(insert,(self.z,self.a,start//1000,499,100000000,10000,"sell"))
        first=profile(f,start+500,start+500,12)
        self.assertEqual(first["trades"],2048);self.assertTrue(first["next"])
        with closing(sqlite3.connect(f.db)) as db,db:
            db.execute(insert,(self.z,self.a,start//1000,500,240000000000,20000,"buy"))
        with second_service(f) as peer:
            rest=profile(peer,start+500,start+500,12,cursor=first["next"])
            self.assertEqual((rest["trades"],rest["next"],rest["watermark"]),(3,None,first["watermark"]))
            self.assertEqual(profile(peer,start+500,start+500,12,cursor=first["next"]),rest)
            profile(peer,start+499,start+500,12,cursor=first["next"],want=422)
            profile(peer,start+500,start+500,24,cursor=first["next"],want=422)
            profile(peer,start+500,start+500,12,source="venue-perp",cursor=first["next"],want=422)
            profile(peer,start+500,start+500,12,cursor=first["next"]+"x",want=422)
        latest=profile(f,start+500,start+500,12)
        self.assertGreater(int(latest["watermark"]),int(first["watermark"]))
        self.assertEqual(profile(f,start+500,start+500,12,cursor=latest["next"])["trades"],4)
        self.assertEqual(profile(f,start+499,start+499,12)["trades"],1)

    def test_empty_ranges_unsupported_sources_sparse_prices_and_legacy_seconds(self):
        f=self.f;start=1709251200000
        for change in [dict(rows=25),dict(source="venue-mark"),dict(symbol="ETHBTC")]:
            profile(f,start,start+999,want=422,**change)
        profile(f,start,start-1,want=422)
        self.assertEqual(profile(f,start,start+999)["bands"],[])
        with closing(sqlite3.connect(f.db)) as db,db:
            db.execute("INSERT INTO fills(buy,sell,venue,symbol,created,price,quantity) VALUES(?,?,'perp','ETH',?,?,?)",
                       (self.z,self.a,start//1000,9223372036854775807,9223372036854775807))
        band,=profile(f,start,start,source="venue-perp")["bands"]
        self.assertEqual(band["last"]["precision"],"s")
        self.assertEqual(band["base"][:2],["0","0"])
        self.assertEqual(band["base"][2],"92233720368.54775807")
        self.assertEqual(Decimal(band["quote"][2]),Decimal(str(((2**63-1)**2//10**8)//10**8)+"."+str(((2**63-1)**2//10**8)%10**8).zfill(8)))
        self.assertEqual(profile(f,start+1,start+999,source="venue-perp")["trades"],0)
