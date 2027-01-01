"""Verify an upgrade with a live merchant, a pending device change, TLS mail and ledger recovery."""
from contextlib import ExitStack, closing
from copy import copy
from email import policy
from email.parser import BytesParser
from pathlib import Path
import argparse
import json
import secrets
import socket
import socketserver
import sqlite3
import threading
import time

import fixture
from run_account_protection import prepare
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_device_activity import deny,pending
from test_ledger_recovery import command
from test_mail_transport import Relay,certificate


def finances(db):
    with closing(sqlite3.connect(db)) as c:
        return {table:c.execute("SELECT * FROM "+table+" ORDER BY rowid").fetchall() for table in
            ("wallets","movements","orders","p2p_orders","ads","merchant_terms","withdrawals")}


def main(previous):
    current=fixture.BIN
    with ExitStack() as stack:
        stack.callback(setattr,fixture,"BIN",current)
        if previous:fixture.BIN=previous.resolve(strict=True)
        e=FundedExchange(stack);f=e.f
        t,uid,creds,buyer,order=prepare(e)
        d=secrets.token_hex(32)
        proof=f.email_proof("device",{**creds,"deviceLabel":"待审核手机"},d)
        before=finances(f.db)
        ca=certificate(f.path)
        original=dict(f.env)
        with socket.socket() as reserved:
            reserved.bind(("127.0.0.1",0));port=reserved.getsockname()[1]
        f.stop();fixture.BIN=current
        f.env={**original,"EXCHANGE_SMTP_HOST":"localhost","EXCHANGE_SMTP_TLS":"implicit","EXCHANGE_SMTP_PORT":str(port),
            "EXCHANGE_MAIL_FROM":"exchange@integration.test","EXCHANGE_SMTP_CA_FILE":str(f.path/"root.crt")}
        f.start()
        assert finances(f.db)==before
        assert command(f,"audit-device-activity")["notices"]==0
        req,=pending(f,t)["items"]
        if previous:assert req["peerIp"] is None and req["label"] is None
        ack=deny(f,t,req["id"])
        message=lambda:f.api("/auth/security",t)["events"][0]["notice"]
        e.case.wait_for(lambda:message()["state"]=="queued" and message()["attempts"]>=1)
        with closing(sqlite3.connect(f.db)) as c:mid=c.execute("SELECT mail_id FROM device_change_mail WHERE seq=?",(int(ack["event"]),)).fetchone()[0]
        assert finances(f.db)==before and e.case.wallet(t,"merchant_bond",field="held")==50
        assert f.api("/c2c/orders/"+order,buyer)["state"]=="paid"
        # Roll an old writer through the same ledger. It sees the original code consumed.
        if previous:
            fixture.BIN=previous
            try:
                with second_service(f) as old:
                    old.api("/login",data={**creds,**proof},device=d,want=422)
            finally:fixture.BIN=current
        with socketserver.ThreadingTCPServer(("127.0.0.1",port),Relay) as relay:
            relay.context=ca;relay.mode="implicit";relay.smtp_utf8=True;relay.messages=[];relay.daemon_threads=True;relay.received_plaintext=False
            threading.Thread(target=relay.serve_forever,daemon=True).start()
            try:
                f.stop();f.start()
                with second_service(f) as peer:
                    assert deny(peer,t,req["id"])==ack
                    e.case.wait_for(lambda:message()["state"]=="sent",35)
                    assert message()["attempts"]>=2 and message()["transport"]=="smtp"
                    delivered=[BytesParser(policy=policy.default).parsebytes(raw) for raw in relay.messages]
                    letters=[m for m in delivered if str(m["Message-ID"]).startswith("<device-event-")]
                    assert len(letters)==1 and not relay.received_plaintext,(len(letters),len(delivered),relay.received_plaintext)
                    mail=letters[0]
                    assert str(mail["Message-ID"])=="<"+mid+"@notify.exchange.invalid>" and str(mail["To"])==creds["email"]
                    assert "已拒绝一次换机申请" in mail.get_content() and "验证码" not in mail.get_content()
            finally:relay.shutdown()
        f.stop();f.env=original;f.start()
        if previous:
            fixture.BIN=previous
            try:
                with second_service(f) as old:
                    staff_key=secrets.token_hex(32);staff=f.staff["客服坐席"]
                    sproof=old.email_proof("device",{**staff,"deviceLabel":"旧版工作台"},staff_key)
                    st=old.api("/login",data={**staff,**sproof,"deviceLabel":"旧版工作台"},device=staff_key)["token"]
                    old_event=f.api("/auth/security",st,device=staff_key)["events"][0]
                    assert old_event["action"]=="device" and old_event["connection"] is None and old_event["notice"]
            finally:fixture.BIN=current
        assert finances(f.db)==before
        # Respect the normal 45-second resend interval, then authorize a different installation.
        while time.time()<req["requestedAtMs"]/1000+46:time.sleep(.3)
        second=secrets.token_hex(32)
        valid=f.email_proof("device",{**creds,"deviceLabel":"商家替换手机"},second)
        rid=pending(f,t)["items"][0]["id"]
        switched=f.api("/login",data={**creds,**valid,"deviceLabel":"商家替换手机"},device=second)["token"]
        fresh=copy(f);fresh.device=second
        e.case.wait_for(lambda:fresh.api("/auth/security",switched)["events"][0]["notice"]["state"]=="sent")
        activity=fresh.api("/auth/security",switched)["events"][0]
        assert activity["request"]["id"]==rid and activity["connection"]=={"ip":"127.0.0.1","thisInstallation":True}
        f.api("/me",t,want=401)
        assert finances(f.db)==before
        fresh.release(switched,order)
        assert e.case.wallet(buyer)==10
        opened=next(o for o in fresh.api("/me",switched)["orders"] if o["state"]=="open")
        fresh.cmd(switched,"cancel_order",id=opened["id"])
        assert command(f,"audit-wallets")["mismatches"]==0
        key=f.path/"recovery.key";bundle=f.path/"encrypted";target=f.path/"review"
        recipient=command(f,"ledger-recovery-key",key)["recipient"]
        authority=command(f,"ledger-backup-authority")["authority"]
        command(f,"backup-ledger",recipient,bundle)
        restored=command(f,"restore-ledger",bundle,authority,key,target)
        assert restored["state"]=="review" and restored["mismatches"]==0
        copydb=target/"exchange.sqlite3"
        assert finances(copydb)==finances(f.db)
        report=command(f,"audit-device-activity",db=copydb)
        assert report["declined"]==1 and report["sent"]==report["notices"] and report["mismatches"]==0
        print(json.dumps(dict(upgraded=bool(previous),denials=1,notices=report["sent"],tlsAccepted=1,oldSessionRevoked=True,
            spotReserveReleasedUSDT=190,escrowReleasedUSDT=10,merchantBondUSDT=50,restored="review",mismatches=0)))


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--upgrade-from",type=Path)
    main(parser.parse_args().upgrade_from)
