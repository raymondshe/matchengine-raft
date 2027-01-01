"""Device-bound activity, revocation of a single pending authorization and security mail."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
import socketserver
import sqlite3
from threading import Barrier,Event,Thread

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_email_security import new_device
from test_ledger_recovery import command
from test_mail_transport import Relay,certificate


def pending(f,t,device=None):
    return f.api("/auth/device-requests",t,device=device)


def deny(f,t,r,device=None,want=200):
    return f.api("/auth/device-requests/"+r+"/decline",t,{},device=device,want=want)


class DeviceActivity(ExpressCase):
    def setUp(self):
        super().setUp()
        self.owner,self.uid,self.creds=self.user("受信手机")
        self.alt=new_device()

    def ask(self,label="备用手机",key=None):
        return self.f.email_proof("device",{**self.creds,"deviceLabel":label},key or self.alt)

    def page(self,t=None,device=None):
        return self.f.api("/auth/security",t or self.owner,device=device)

    def tearDown(self):
        report=command(self.f,"audit-device-activity")
        self.assertEqual(report["mismatches"],0,report)
        super().tearDown()

    def test_owner_denial_is_single_use_private_and_survives_cleanup(self):
        f=self.f
        self.credit(self.owner,50);self.move(self.owner,"spot",20)
        order=self.order(self.owner,"buy",".01",1900)
        proof=self.ask()
        p=pending(f,self.owner)
        self.assertEqual(p["owner"],self.uid)
        request,=p["items"]
        self.assertEqual((request["label"],request["peerIp"],request["status"]),("备用手机","127.0.0.1","ready"))
        self.assertRegex(request["id"],"^[0-9a-f]{32}$")
        self.assertEqual(request["expiresAtMs"]-request["requestedAtMs"],600000)
        other,_,_=self.user("另一个顾客")
        for t in (other,self.support,self.admin):
            self.assertEqual(pending(f,t)["items"],[])
            deny(f,t,request["id"],want=404)
        f.api("/auth/device-requests",self.owner,device=self.alt,want=401)
        deny(f,self.owner,request["id"],device=self.alt,want=401)
        r=deny(f,self.owner,request["id"])
        self.assertEqual((r["owner"],r["request"],r["state"]),(self.uid,request["id"],"declined"))
        self.assertEqual(pending(f,self.owner)["items"],[])
        f.api("/login",data={**self.creds,**proof},device=self.alt,want=422)
        self.assertEqual(self.wallet(self.owner,"spot",field="held"),19)
        self.assertEqual(f.api("/orders/receipt?order="+order["id"],self.owner)["detail"]["state"],"open")
        with closing(sqlite3.connect(f.db)) as db,db:
            db.execute("PRAGMA foreign_keys=ON")
            db.execute("DELETE FROM email_challenges WHERE id=?",(proof["challenge"],))
        f.stop();f.start()
        self.assertEqual(deny(f,self.owner,request["id"]),r)
        self.wait_for(lambda:self.page()["events"][0]["notice"]["state"]=="sent")
        event=self.page()["events"][0]
        self.assertEqual((event["action"],event["id"],event["at_ms"]),("device_declined",r["event"],r["declinedAtMs"]))
        self.assertEqual(event["connection"],{"ip":"127.0.0.1","thisInstallation":True})
        self.assertEqual(event["request"],{k:request[k] for k in ("id","label","peerIp","requestedAtMs")})
        letter,=list((f.path/"mailbox").glob("device-event-*.eml"))
        contents=letter.read_text()
        self.assertIn("已拒绝一次换机申请",contents)
        self.assertIn("活动编号 #"+r["event"],contents)
        self.assertIn("To: "+self.creds["email"],contents)
        self.assertEqual(letter.stat().st_mode & 0o777,0o600)
        for field in (proof["challenge"],proof["code"],self.creds["password"],self.owner,self.alt,f.device):
            self.assertNotIn(field,contents)
            self.assertNotIn(field,json.dumps(p))
            self.assertNotIn(field,json.dumps(event))
        self.assertNotIn("验证码",contents)
        f.cmd(self.owner,"cancel_order",id=order["id"])

    def test_new_device_grant_binds_original_request_and_supersedes_old_session(self):
        f=self.f
        proof=self.ask("发起换机时的设备名称")
        item,=pending(f,self.owner)["items"]
        grant=f.api("/login",data={**self.creds,**proof,"deviceLabel":"登录后的设备名称"},device=self.alt)["token"]
        pending_page=pending(f,grant,self.alt)
        self.assertEqual(pending_page["items"],[])
        f.api("/auth/security",self.owner,want=401)
        deny(f,self.owner,item["id"],want=401)
        deny(f,grant,item["id"],device=self.alt,want=409)
        events=self.page(grant,self.alt)["events"]
        first,initial=events[:2]
        self.assertEqual((first["label"],first["action"]),("登录后的设备名称","device"))
        self.assertEqual(first["request"]["label"],item["label"])
        self.assertEqual(first["connection"],{"ip":"127.0.0.1","thisInstallation":True})
        self.assertFalse(initial["connection"]["thisInstallation"])
        self.assertIsNone(initial["request"])
        self.assertIsNone(initial["notice"])
        self.wait_for(lambda:self.page(grant,self.alt)["events"][0]["notice"]["state"]=="sent")
        self.assertEqual(self.page(grant,self.alt)["events"][0]["notice"]["attempts"],1)

    def test_only_unexpired_current_generation_other_installations_are_actionable(self):
        f=self.f
        first=self.ask()
        first_id=pending(f,self.owner)["items"][0]["id"]
        # Elapse only the resend interval, issue another real challenge and verify supersession.
        with closing(sqlite3.connect(f.db)) as db,db:
            db.execute("UPDATE email_challenges SET created=created-46 WHERE id=?",(first["challenge"],))
        second=self.ask("同设备重新申请")
        live,=pending(f,self.owner)["items"]
        self.assertNotEqual(live["id"],first_id)
        deny(f,self.owner,first_id,want=409)
        with closing(sqlite3.connect(f.db)) as db,db:
            db.execute("UPDATE email_challenges SET created=created-46,expires=unixepoch()-1 WHERE id=?",(second["challenge"],))
        self.assertEqual(pending(f,self.owner)["items"],[])
        deny(f,self.owner,live["id"],want=409)
        self.ask("当前受信设备",f.device)
        self.assertEqual(pending(f,self.owner)["items"],[])
        self.assertFalse(any(e["action"]=="device_declined" for e in self.page()["events"]))

    def test_revocation_races_a_grant_across_two_processes(self):
        f=self.f
        proof=self.ask();rid=pending(f,self.owner)["items"][0]["id"]
        with second_service(f) as peer,ThreadPoolExecutor(2) as pool:
            barrier=Barrier(2)
            def stop():
                barrier.wait();return deny(f,self.owner,rid,want=(200,401))
            def move():
                barrier.wait();return peer.api("/login",data={**self.creds,**proof},device=self.alt,want=(200,422))
            old=pool.submit(stop);new=pool.submit(move)
            left,right=old.result(),new.result()
            self.assertNotEqual("event" in left,"token" in right)
            active,d=(right["token"],self.alt) if "token" in right else (self.owner,f.device)
            events=peer.api("/auth/security",active,device=d)["events"]
            self.assertEqual(len([e for e in events if e.get("request",{}) and e["request"]["id"]==rid]),1)
            self.assertEqual(pending(peer,active,d)["items"],[])

    def test_concurrent_retries_keep_one_denial_and_one_message(self):
        f=self.f;self.ask()
        rid=pending(f,self.owner)["items"][0]["id"]
        with second_service(f) as peer,ThreadPoolExecutor(8) as pool:
            gate=Barrier(8)
            def one(i):
                gate.wait();return deny((f,peer)[i%2],self.owner,rid)
            results=list(pool.map(one,range(8)))
            self.assertTrue(all(r==results[0] for r in results))
            self.wait_for(lambda:self.page()["events"][0]["notice"]["state"]=="sent")
        self.assertEqual(len(list((f.path/"mailbox").glob("device-event-*.eml"))),1)
        self.assertEqual(command(f,"audit-device-activity")["declined"],1)

    def test_staff_devices_use_their_own_private_activity_and_admin_checks_totals(self):
        f=self.f
        for role in (self.owner,self.support):f.api("/staff/auth/device-activity/audit",role,want=403)
        proof=f.email_proof("device",{**f.staff["客服坐席"],"deviceLabel":"值班浏览器"},self.alt)
        item,=pending(f,self.support)["items"]
        deny(f,self.admin,item["id"],want=404)
        event=deny(f,self.support,item["id"])
        self.assertEqual(event["owner"],self.page(self.support)["owner"])
        f.api("/login",data={**f.staff["客服坐席"],**proof},device=self.alt,want=422)
        self.wait_for(lambda:self.page(self.support)["events"][0]["notice"]["state"]=="sent")
        self.assertIn("工作人员入口",next((f.path/"mailbox").glob("device-event-*.eml")).read_text())
        audit=f.api("/staff/auth/device-activity/audit",self.admin)
        self.assertEqual((audit["sent"],audit["declined"],audit["mismatches"]),(1,1,0))
        self.assertNotIn("127.0.0.1",json.dumps(audit))

    def test_reject_while_verification_email_is_in_flight(self):
        f=self.f
        # Keep the local TLS exchange open until the trusted installation has
        # committed its decision. Delivery must never make that code usable again.
        entered,proceed=Event(),Event()
        class DelayedRelay(Relay):
            def handle(self):
                entered.set()
                if proceed.wait(8):super().handle()
        ctx=certificate(f.path)
        with socketserver.ThreadingTCPServer(("127.0.0.1",0),DelayedRelay) as relay:
            relay.daemon_threads=True;relay.context=ctx;relay.mode="implicit"
            relay.messages=[];relay.received_plaintext=False;relay.smtp_utf8=True
            Thread(target=relay.serve_forever,daemon=True).start()
            try:
                f.stop();f.env.update(EXCHANGE_SMTP_HOST="localhost",EXCHANGE_SMTP_TLS="implicit",
                    EXCHANGE_SMTP_PORT=str(relay.server_address[1]),EXCHANGE_MAIL_FROM="exchange@integration.test",
                    EXCHANGE_SMTP_CA_FILE=str(f.path/"root.crt"));f.start()
                with ThreadPoolExecutor(1) as pool:
                    future=pool.submit(f.api,"/auth/challenge",data={**self.creds,"purpose":"device","deviceLabel":"待投递手机"},device=self.alt,want=409)
                    self.assertTrue(entered.wait(5))
                    row,=pending(f,self.owner)["items"]
                    self.assertEqual(row["status"],"sending")
                    deny(f,self.owner,row["id"]);proceed.set()
                    self.assertIn("已失效",future.result()["error"])
                self.wait_for(lambda:self.page()["events"][0]["notice"]["state"]=="sent")
                self.assertFalse(relay.received_plaintext)
                self.assertEqual(self.page()["events"][0]["notice"]["transport"],"smtp")
                self.assertEqual(pending(f,self.owner)["items"],[])
                with closing(sqlite3.connect(f.db)) as db:
                    r=db.execute("SELECT status FROM email_challenges e JOIN device_login_requests r ON r.challenge=e.id WHERE r.id=?",(row["id"],)).fetchone()
                    self.assertEqual(r,("used",))
            finally:proceed.set();relay.shutdown()

    def test_readonly_audit_detects_missing_notice_on_a_copy(self):
        f=self.f;self.ask();deny(f,self.owner,pending(f,self.owner)["items"][0]["id"])
        backup=f.path/"activity-copy.sqlite3"
        with closing(sqlite3.connect(f.db)) as source,closing(sqlite3.connect(backup)) as db:
            source.backup(db)
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute("DELETE FROM device_change_mail")
            db.rollback()
            guard=db.execute("SELECT sql FROM sqlite_schema WHERE name='device_mail_retain'").fetchone()[0]
            db.execute("DROP TRIGGER device_mail_retain");db.execute("DELETE FROM device_change_mail");db.execute(guard);db.commit()
        self.assertIn("设备安全活动",command(f,"audit-device-activity",db=backup,ok=False))
