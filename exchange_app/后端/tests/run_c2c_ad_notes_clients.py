"""A funded merchant in signed H5, a taker in HTTPS or on the selected wireless handset, and the staff desk."""
import argparse
import json
import os
import sqlite3
import subprocess
from contextlib import ExitStack, closing, nullcontext
from pathlib import Path
from urllib.parse import urlsplit

from android_app_fixture import FRONT, installed_app

HERE = Path(__file__).resolve().parent
os.environ.setdefault("EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server"))
from run_insurance_settlements import FundedExchange


def run(serial, screens):
    host = json.loads((FRONT / "config/debug-server.json").read_bytes())["host"] if serial else None
    with ExitStack() as stack:
        exchange = FundedExchange(stack, host=host)
        f, case = exchange.f, exchange.case
        maker, mid, merchant = case.user("notes-demo-shop")
        _, buyer, customer = case.user("notes-demo-buyer")
        exchange.deposit(maker, 150)
        f.cmd(maker, "merchant_apply")
        f.cmd(exchange.admin, "merchant_review", target=mid, decision="approved", required="100", reason="隔离客户端联调")
        f.cmd(maker, "merchant_pledge", quantity="100")
        cert, key = f.path / "localhost.crt", f.path / "localhost.key"
        subprocess.run(["openssl","req","-x509","-newkey","rsa:2048","-nodes","-days","1","-subj","/CN=localhost",
                        "-addext","subjectAltName=DNS:localhost,IP:127.0.0.1","-keyout",key,"-out",cert],
                       check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        result = f.path / "notes-result.json"
        remarks, greeting = "请按本单金额付款。\n请核对所选通道。", "已接单，有问题请在本单留言。"
        if screens: screens.mkdir(parents=True, exist_ok=True)
        client = installed_app(serial, host, urlsplit(f.base).port) if serial else nullcontext((None, "HTTPS", None))
        with client as (port, model, _):
            config = dict(flow="c2c-ad-notes", serial=serial, port=port, base=f.base, key=str(key), cert=str(cert),
                          credentials=customer, merchant=merchant, admin=f.staff["平台管理员"], mailbox=str(f.path/"mailbox"),
                          remarks=remarks, greeting=greeting, screens=str(screens) if screens else "", result=str(result))
            subprocess.run(["node", HERE/"browser_device_flow.cjs"], input=json.dumps(config).encode(),check=True,timeout=300)
        order = json.loads(result.read_bytes())["order"]
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT buyer,seller,quantity,fiat FROM p2p_orders WHERE id=?", (order,)).fetchone() == (buyer,mid,200_000_000,1_400_000_000)
            assert db.execute("SELECT sender,body FROM c2c_messages WHERE order_id=? ORDER BY seq",(order,)).fetchall() == [(mid,greeting),(buyer,"OK")]
            assert db.execute("SELECT n.remarks FROM c2c_remarks_approvals p JOIN c2c_ad_notes n ON n.ad=p.ad WHERE order_id=?",(order,)).fetchone() == (remarks,)
        f.cli("audit-c2c")
        f.cli("audit-wallets")
        print(model, "2 USDT 单笔托管、两条聊天、广告改版与原报价均已对账", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    client=parser.add_mutually_exclusive_group(required=True)
    client.add_argument("--serial")
    client.add_argument("--web", action="store_true")
    parser.add_argument("--screens",type=Path)
    args = parser.parse_args()
    run(args.serial,args.screens)
