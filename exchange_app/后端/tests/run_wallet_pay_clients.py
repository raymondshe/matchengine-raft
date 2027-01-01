"""Exercise the actual mobile and staff pages with a disposable TLS bridge and grants."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
from contextlib import closing

HERE = Path(__file__).resolve().parent
os.environ.setdefault("EXCHANGE_TEST_SERVER", str(HERE.parent/"target/release/exchange-server"))
from fixture import Instance


def main():
    with Instance(sandbox=True) as f:
        key, cert = f.path/"key.pem", f.path/"cert.pem"
        subprocess.run(["openssl","req","-x509","-newkey","rsa:2048","-nodes","-sha256","-days","1",
                        "-subj","/CN=localhost","-addext","subjectAltName=DNS:localhost,IP:127.0.0.1",
                        "-keyout",key,"-out",cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        refund=os.getenv("EXCHANGE_PAY_REFUND")=="1"
        payload=dict(flow="wallet-pay",dropPaymentReply=True,refund=refund,dropRefundReply=refund,base=f.base,key=str(key),cert=str(cert),
                     mailbox=str(f.path/"mailbox"),png=str(f.path/"pay.png"),
                     admin=f.staff["平台管理员"],support=f.staff["客服坐席"])
        subprocess.run(["node",HERE/"browser_device_flow.cjs"],input=json.dumps(payload).encode(),timeout=200,check=True)
        if refund:
            with closing(sqlite3.connect(f.db)) as db:
                assert db.execute("SELECT prior,cumulative FROM pay_refunds ORDER BY seq").fetchall()==[(0,234567890),(234567890,1234567890)]
                assert db.execute("SELECT COUNT(*) FROM pay_receipts").fetchone()==(3,)
                assert db.execute("SELECT free FROM wallets WHERE wallet='funding' AND asset='USDT' AND uid IN (SELECT sender FROM pay_receipts) ORDER BY free").fetchall()==[(0,),(100000000000,)]
                assert db.execute("SELECT count(*) FROM support_cases WHERE kind='wallet_pay' AND reference IN (SELECT id FROM pay_refunds)").fetchone()==(1,)
            f.cli("audit-wallets")
            f.cli("audit-support")
            print("Browser refunds, response recovery, two-sided balances, staff and ticket reconciled.")
            return
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT count(*) FROM pay_receipts").fetchone()==(1,)
            assert db.execute("SELECT free FROM wallets WHERE wallet='funding' AND asset='USDT' AND uid IN (SELECT sender FROM pay_receipts UNION SELECT recipient FROM pay_receipts) ORDER BY free").fetchall()==[(0,),(98765432110,)]
            assert db.execute("SELECT free FROM wallets WHERE wallet='spot' AND asset='USDT' AND uid=(SELECT recipient FROM pay_receipts)").fetchone()==(1234567890,)
            assert db.execute("SELECT count(*) FROM support_cases WHERE kind='wallet_pay' AND reference=(SELECT id FROM pay_receipts)").fetchone()==(1,)
        f.cli("audit-wallets")
        f.cli("audit-support")
        print("Browser transfer, exact wallet legs and support ticket reconciled.")


if __name__=="__main__":
    main()
