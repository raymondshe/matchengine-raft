"""Verify the customer's CSVs in Android Downloads using one selected wireless development device."""
import argparse
import hashlib
import json
import os
import re
import sqlite3
import subprocess
import tempfile
from contextlib import ExitStack, closing
from pathlib import Path
from urllib.parse import urlsplit

HERE=Path(__file__).resolve().parent
ROOT=HERE.parents[1]
FRONT=ROOT/'前端'
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from run_ethereum_deposits import funded_recipient,check_receipts
from run_insurance_settlements import FundedExchange
from run_browser_devices import match_history
from android_app_fixture import installed_app
from statement_fixture import verify_balances,verify_trades


def run(serial,artifacts):
    host=json.loads((FRONT/'config/debug-server.json').read_bytes())['host']
    with ExitStack() as stack:
        temp=Path(stack.enter_context(tempfile.TemporaryDirectory(prefix='exchange-android-statements-')))
        exchange=FundedExchange(stack,host=host)
        f,case=exchange.f,exchange.case
        customer=funded_recipient(exchange,'mobile-statement');check_receipts(exchange,customer)
        peer,_,_=case.user('mobile-statement-peer');exchange.deposit(peer,100);case.move(peer,'spot',50)
        matched=match_history(exchange,customer['user'],peer,peer)
        port=urlsplit(f.base).port
        with installed_app(serial,host,port) as (local,model,adb):
            cfg=dict(serial=serial,port=local,base=f.base,credentials=customer['credentials'],
                     mailbox=str(f.path/'mailbox'),scratch=str(temp),screens=str(artifacts) if artifacts else '')
            subprocess.run(['node',HERE/'android_statement_client.cjs'],input=json.dumps(cfg).encode(),check=True,timeout=250)
            with closing(sqlite3.connect(f.db.as_uri()+'?mode=ro',uri=True)) as db:
                reports=db.execute("SELECT seq,id,kind,rows_written,byte_count FROM account_statements WHERE uid=? AND state='ready'",(customer['uid'],)).fetchall()
                assert {r[2] for r in reports}=={'ledger','trades'}
                for n,report,kind,rows,size in reports:
                    pattern='exchange-'+kind+'-*-'+report+'.csv'
                    localfile,=temp.glob(pattern)
                    assert re.fullmatch(r'exchange-(ledger|trades)-[0-9-]+-[a-f0-9-]{36}\.csv',localfile.name)
                    contents=localfile.read_bytes()
                    stored=b''.join(x[0] for x in db.execute('SELECT data FROM statement_csv_parts WHERE statement=? ORDER BY part',(n,)))
                    assert len(contents)==size and stored==contents
                    counted=verify_trades(contents,customer['uid'],matched) if kind=='trades' else verify_balances(contents,customer['uid'])
                    assert counted==rows
                    # Remove only the exact file produced in this disposable run, after comparing its contents.
                    devicefile='/sdcard/Download/'+localfile.name
                    assert adb('shell','sha256sum',devicefile).split()[0]==hashlib.sha256(contents).hexdigest()
                    adb('shell','rm',devicefile)
                    print(model,kind,counted,'CSV rows verified from the user-selected Downloads folder',flush=True)
            for audit in ('audit-wallets','audit-spot-settlements','audit-perp-closes'): f.cli(audit)

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--serial',required=True)
    parser.add_argument('--screenshots',type=Path)
    args=parser.parse_args()
    if args.screenshots:args.screenshots.mkdir(parents=True,exist_ok=True)
    run(args.serial,args.screenshots)
