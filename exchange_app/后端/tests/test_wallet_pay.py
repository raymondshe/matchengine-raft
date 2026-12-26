"""Two-party funding payments on disposable, signed servers. No outside wallets or mail."""
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import json
import re
import sqlite3
from threading import Barrier
from urllib.error import HTTPError
from urllib.request import Request, urlopen
import uuid

from authenticator_fixture import enable, otp, setup
from test_c2c_incoming import second_service
import test_trade_commissions as fees
from test_platform import PlatformCase
from withdrawal_book_fixture import change, settings

BASE = "/wallets/pay"


def op():
    return uuid.uuid4().hex


def authorization(server, payer, terms, key):
    issued = server.api(BASE+"/challenge", payer, terms, key)
    assert issued["terms"] == terms
    assert issued["delivery"] == "local-mailbox"
    assert issued["expires"] <= terms["expires"]
    letter = (server.path/"mailbox"/(issued["challenge"]+".eml")).read_text()
    assert terms["id"] in letter and terms["recipient"] in letter
    assert terms["amount"]+" "+terms["asset"] in letter and "站内付款" in letter
    return dict(terms=terms, challenge=issued["challenge"], code=re.search(r"验证码 (\d{8})",letter)[1])


class WalletPay(PlatformCase):
    setUpClass = classmethod(lambda cls: None)
    sql = fees.TradingCommissions.sql

    def setUp(self):
        fees.TradingCommissions.setUp(self)
        self.a, self.aid, self.account = self.user("付款方")
        self.b, self.bid, _ = self.user("收款方")
        self.credit(self.a, 25)

    def request(self, amount="3.4", asset="USDT"):
        q = self.f.cmd(self.b,"pay_request",amount=amount,asset=asset)
        self.assertEqual(q["recipient"],self.bid)
        return q

    def prepare(self, amount="3.4", asset="USDT"):
        q = self.request(amount,asset)
        n = op()
        return q,n,authorization(self.f,self.a,q,n)

    def freeze(self, who, value=True):
        self.f.cmd(self.admin,"user_control",target=who,field="frozen",value=value,reason="收付保护测试")

    def audit(self,count=1):
        report=self.f.api("/staff/ledger/audit",self.admin)
        self.assertEqual((report["walletPayments"],report["mismatches"]),(count,0),report)
        self.f.cli("audit-wallets")
        self.f.cli("audit-support")

    def test_qr_signup_to_bilateral_receipts_and_authorized_support(self):
        f=self.f
        q=self.request("0.00000001")
        url=BASE+"/qr?id="+q['id']
        f.api(url,self.a,want=422)
        qr=f.api(url,self.b)
        self.assertEqual(qr["terms"],q)
        raw=base64.b64decode(qr["base64"])
        def scan(path):
            headers=f.request_headers(path,'POST',raw,self.a)
            req=Request(f.base+'/api'+path,data=raw,headers={**headers,'Content-Type':'image/png'})
            try:r=urlopen(req,timeout=10)
            except HTTPError as e:r=e
            with r:return r.status,json.load(r)
        status,decoded=scan(BASE+"/scan")
        self.assertEqual((status,decoded["qr"]),(200,qr["code"]))
        self.assertEqual(scan("/c2c/payment-methods/scan/wechat")[0],422)
        args=dict(code=qr["code"])
        f.api(BASE+"/preview",self.b,args,want=422)
        self.assertEqual(f.api(BASE+"/preview",self.a,args)["terms"],q)
        key=op()
        proof=authorization(f,self.a,q,key)
        self.assertEqual(authorization(f,self.a,q,key),proof)
        self.assertIsNone(f.api(BASE+"/receipt",self.a,q,key)["item"])
        received=f.api(BASE+"/confirm",self.a,proof,key)
        self.assertEqual(received["state"],"sent")
        self.assertEqual(self.wallet(self.a),Decimal("24.99999999"))
        self.assertEqual(self.wallet(self.b),Decimal(".00000001"))
        self.assertEqual(f.api(BASE+"/receipt",self.a,q,key)["item"],received)
        self.assertEqual(f.api(BASE+"/challenge",self.a,q,key)["item"],received)
        f.api(BASE+"/receipt",self.a,{**q,"amount":"1000"},key,want=422)
        f.api(BASE+"/preview",self.a,args,want=422)
        f.cmd(self.b,"pay_cancel",id=q["id"],want=422)
        f.api(url,self.b,want=422)
        ref={"id":q["id"],"type":"wallet_pay"}
        outsider=self.user("无关者")[0]
        for token in (outsider,self.a,self.agent):
            f.api("/staff/wallets/pay",token,want=403)
        f.api(BASE+"?owner="+self.bid,self.a,want=422)
        self.assertEqual(f.api(BASE+"?id="+q["id"],outsider)["items"],[])
        f.api("/tickets/receipt",outsider,ref,want=422)
        desk=f.api("/staff/wallets/pay?owner="+self.bid+"&id="+q["id"],self.admin)["items"][0]
        self.assertNotIn("challenge",desk)
        for token,direction,leg in ((self.a,"sent","debit"),(self.b,"received","credit")):
            r=f.api(BASE,token)["items"][0]
            self.assertEqual((r["movement"],r["state"]),(desk[leg],direction))
            self.assertEqual(f.api("/tickets/receipt",token,ref)["current"],r)
            records=f.api("/tickets/records?type=wallet_pay&reference="+q['id'],token)["items"]
            self.assertEqual(records[0]["state"],direction)
            tid=f.cmd(token,"ticket",receipt=ref,body="请核对站内收付")["id"]
            path="/tickets/"+tid+"/messages"
            self.assertIsNone(f.api(path,self.agent)["caseReceipt"])
            f.cmd(self.agent,"claim_ticket",id=tid)
            self.assertEqual(f.api(path,self.agent)["caseReceipt"]["initial"],r)
        f.stop()
        f.start()
        self.assertEqual(received,f.api(BASE+"/confirm",self.a,{**proof,"code":""},key))
        self.audit()

    def test_same_request_races_two_processes_and_two_independent_payers(self):
        f=self.f
        other,_,_=self.user("另一付款人")
        self.credit(other,10)
        q,key,proof=self.prepare()
        key2=op()
        proof2=authorization(f,other,q,key2)
        with second_service(f) as peer,ThreadPoolExecutor(4) as pool:
            barrier=Barrier(4)
            def execute(args):
                server,payer,data,nonce=args
                barrier.wait(timeout=10)
                return server.api(BASE+"/confirm",payer,data,nonce,want=(200,422))
            results=list(pool.map(execute,[(s,t,p,k) for t,p,k in ((self.a,proof,key),(other,proof2,key2)) for s in (f,peer)]))
        ok=[r for r in results if r.get("id")]
        self.assertEqual(len(ok),2)
        self.assertEqual(ok[0],ok[1])
        self.assertEqual(self.wallet(self.b),Decimal("3.4"))
        self.assertEqual(self.wallet(self.a)+self.wallet(other),Decimal("31.6"))
        self.audit()

    def test_amount_receiver_attempt_limits_and_session_protection(self):
        f=self.f
        q,k,p=self.prepare()
        for fields in [dict(recipient=self.aid),dict(asset="ETH"),dict(amount="2"),dict(expires=q["expires"]+1)]:
            f.api(BASE+"/confirm",self.a,{**p,"terms":{**q,**fields}},k,want=422)
        f.api(BASE+"/confirm",self.a,p,op(),want=422)
        f.api(BASE+"/confirm",self.a,p,k,want=401,device="2"*64)
        other=self.request()
        f.api(BASE+"/confirm",self.a,{**p,"terms":other},k,want=422)
        for _ in range(5):
            f.api(BASE+"/confirm",self.a,{**p,"code":("00000001" if p["code"]=="00000000" else "00000000")},k,want=422)
        f.api(BASE+"/confirm",self.a,p,k,want=422)
        new_key=op()
        proof=authorization(f,self.a,other,new_key)
        login=f.api("/login",data=self.account)["token"]
        f.api(BASE+"/confirm",self.a,p,k,want=401)
        f.api(BASE+"/confirm",login,proof,new_key,want=422)
        self.assertEqual(self.wallet(self.b),0)
        self.audit(0)

    def test_frozen_or_cancelled_during_confirmation_and_recheck_policy(self):
        f=self.f
        q,n,p=self.prepare()
        f.cmd(self.a,"pay_cancel",id=q["id"],want=422)
        f.cmd(self.b,"pay_cancel",id=q["id"])
        f.api(BASE+"/confirm",self.a,p,n,want=422)
        for who in (self.aid,self.bid):
            q,n,p=self.prepare()
            self.freeze(who)
            f.api(BASE+"/confirm",self.a,p,n,want=(403,422))
            self.freeze(who,False)
            f.api(BASE+"/confirm",self.a,p,n,want=422)
        q,n,p=self.prepare()
        change(f,self.a,settings(0,True,24))
        self.assertTrue(f.api(BASE,self.a)["whitelist"])
        f.api(BASE+"/confirm",self.a,p,n,want=422)
        f.api(BASE+"/challenge",self.a,q,n,want=422)
        change(f,self.a,settings(1,False))
        self.assertGreater(f.api(BASE,self.a)["holdUntil"],0)
        f.api(BASE+"/confirm",self.a,p,n,want=422)
        self.audit(0)

    def test_second_factor_and_credit_failure_roll_back_both_postings(self):
        f=self.f
        cfg=setup(f,self.a,self.account)
        enable(f,self.a,cfg)
        q,k,p=self.prepare("1")
        self.assertTrue(f.api(BASE+"/challenge",self.a,q,k)["authenticatorRequired"])
        f.api(BASE+"/confirm",self.a,p,k,want=428)
        p["authenticatorCode"]=otp(cfg["setupKey"])
        self.sql("CREATE TRIGGER fail_credit BEFORE INSERT ON movements WHEN NEW.reason='站内收款' BEGIN SELECT RAISE(ABORT,'simulate unavailable credit'); END")
        f.api(BASE+"/confirm",self.a,p,k,want=500)
        self.assertEqual(self.wallet(self.a),25)
        self.assertEqual(self.wallet(self.b),0)
        self.assertEqual(self.sql("SELECT count(*) FROM movements WHERE ref=?",(q["id"],)),[(0,)])
        self.assertEqual(self.sql("SELECT status FROM email_challenges WHERE id=?",(p["challenge"],)),[("ready",)])
        self.sql("DROP TRIGGER fail_credit")
        f.api(BASE+"/confirm",self.a,p,k)
        self.assertTrue(f.api("/staff/wallets/pay",self.admin)["items"][0]["authenticator"])
        self.audit()

    def test_native_asset_spending_rechecked_and_page_cursor_keeps_older_rows(self):
        f=self.f
        q,k,p=self.prepare("5")
        self.move(self.a,"spot","23")
        f.api(BASE+"/confirm",self.a,p,k,want=422)
        self.move(self.a,"funding","23",source="spot")
        f.api(BASE+"/confirm",self.a,p,k)
        self.credit(self.a,1,native=True)
        q2,k2,p2=self.prepare("0.0034","ETH")
        f.api(BASE+"/confirm",self.a,p2,k2)
        self.assertEqual(self.wallet(self.b,asset="ETH"),Decimal("0.0034"))
        first=f.api(BASE+"?limit=1",self.b)
        self.assertEqual(first["items"][0]["id"],q2["id"])
        q3,k3,p3=self.prepare("1")
        f.api(BASE+"/confirm",self.a,p3,k3)
        self.assertEqual(f.api(BASE+"?limit=1&before="+first["next"],self.b)["items"][0]["id"],q["id"])
        f.api(BASE+"?limit=0",self.b,want=422)
        self.audit(3)
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("UPDATE pay_receipts SET sender=recipient WHERE id=?",(q["id"],))
        # Preserve every wallet total while destroying the link between the two legs.
        self.sql("UPDATE movements SET ref='other' WHERE reason='站内收款' AND ref=?",(q["id"],))
        report=f.api("/staff/ledger/audit",self.admin)
        self.assertGreater(report["mismatches"],0)

    def test_expiry_format_cooldown_and_double_submit_request(self):
        f=self.f
        for coin,value in (("XLAN","1"),("USDT","-1"),("EUR","1"),("ETH","0.000000001")):
            f.cmd(self.b,"pay_request",amount=value,asset=coin,want=422)
        for fake in ("https://test.invalid/","wxp://a",op(),"XLP1-1"):
            f.api(BASE+"/preview",self.a,dict(code=fake),want=422)
        n=op()
        submit=lambda:f.cmd(self.b,"pay_request",amount="3",asset="USDT",nonce=n)
        q=submit()
        self.assertEqual(submit(),q)
        self.assertEqual(f.api(BASE,self.b)["pending"],[q])
        f.cmd(self.b,"pay_request",amount="4",asset="USDT",nonce=n,want=422)
        k=op()
        p=authorization(f,self.a,q,k)
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("UPDATE pay_requests SET amount=1 WHERE id=?",(q["id"],))
        self.sql("DROP TRIGGER pay_request_fixed")
        self.sql("UPDATE pay_requests SET created=created-1801,expires=expires-1801 WHERE id=?",(q["id"],))
        f.api(BASE+"/confirm",self.a,p,k,want=422)
        self.assertEqual(f.api(BASE,self.b)["pending"],[])
        account_device="7"*64
        auth=f.email_proof("device",self.account,account_device)
        rotated=f.api("/login",data={**self.account,**auth},device=account_device)["token"]
        self.assertGreater(f.api(BASE,rotated,device=account_device)["holdUntil"],0)
        f.api(BASE+"/challenge",rotated,self.request(),op(),device=account_device,want=422)
        self.audit(0)
