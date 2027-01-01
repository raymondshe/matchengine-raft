"""Place an OPO in the installed app on the selected 22-series wireless Android handset."""
from contextlib import ExitStack, closing
from pathlib import Path
from urllib.parse import urlsplit
import argparse
import json
import os
import sqlite3
import subprocess
import tempfile
import time

from android_app_fixture import FRONT, installed_app
HERE=Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from run_insurance_settlements import FundedExchange
from run_spot_order_lists import fund_from_chain


def run(serial,screens,reduce_working=False):
    host=json.loads((FRONT/'config/debug-server.json').read_bytes())['host']
    with ExitStack() as stack:
        path=Path(stack.enter_context(tempfile.TemporaryDirectory(prefix='exchange-phone-opo-')))
        exchange=FundedExchange(stack,host=host)
        f,case=exchange.f,exchange.case
        buyer,uid,account=case.user('mobile-opo')
        seller,_,_=case.user('mobile-opo-seller')
        peer,_,_=case.user('mobile-opo-bidder')
        exchange.deposit(buyer,300);case.move(buyer,'spot',300)
        exchange.deposit(peer,500);case.move(peer,'spot',500)
        fund_from_chain(case,exchange.node,seller,'ETH',1);case.move(seller,'spot',1,'ETH')
        f.cmd(exchange.admin,'set_trade_fees',venue='spot',symbol='ETH',makerPpm=1300,takerPpm=1300,expected='0')
        with installed_app(serial,host,urlsplit(f.base).port) as (port,model,_):
            config=dict(serial=serial,port=port,base=f.base,credentials=account,mailbox=str(f.path/'mailbox'),
                        scratch=str(path),reduceWorking=reduce_working,screens=str(screens) if screens else '')
            proc=subprocess.Popen(['node',HERE/'android_proceeds_client.cjs'],stdin=subprocess.PIPE)
            proc.stdin.write(json.dumps(config).encode());proc.stdin.close()
            def seen(stage):
                until=time.monotonic()+110
                while time.monotonic()<until:
                    if (path/stage).exists():return
                    assert proc.poll() is None,'app stopped before '+stage
                    time.sleep(.2)
                raise TimeoutError(stage)
            try:
                seen('placed')
                with closing(sqlite3.connect(f.db)) as db:
                    order,=db.execute("SELECT working_id FROM spot_order_lists WHERE owner=?",(uid,)).fetchone()
                item=lambda:f.api('/spot/order-lists?scope=platform&id='+order,exchange.admin)['items'][0]
                assert item()['sizing']=='proceeds'
                case.order(seller,'sell','.04',2000)
                seen('partial')
                assert item()['proceeds']['held']=='0.039948'
                if reduce_working:
                    changes=f.api('/spot/order-lists/'+order+'/reductions?scope=platform',exchange.admin)['items']
                    assert len(changes)==1 and (changes[0]['released'],changes[0]['remaining'])==('60','0.03')
                remaining,stopped,dust=('.03','0.0699','0.000009') if reduce_working else ('.06','0.0998','0.00007')
                case.order(seller,'sell',remaining,2000)
                seen('armed')
                assert item()['proceeds']['returned']==dust
                case.order(peer,'buy','.1098',1890)
                case.order(seller,'sell','.01',1890)
                assert proc.wait(timeout=65)==0
                assert (item()['winner'],item()['child']['filled'])==('stopLoss',stopped)
                with closing(sqlite3.connect(f.db)) as db:
                    assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='spot' AND asset='ETH'",(uid,)).fetchone()==((900 if reduce_working else 7000),0)
                for domain in ('audit-wallets','audit-spot-lists','audit-spot-settlements','audit-trade-fees'):
                    f.cli(domain)
                print(model,'funded over private Ethereum, stopped',stopped,'ETH and returned',dust,'ETH',flush=True)
            finally:
                if proc.poll() is None:
                    proc.terminate();proc.wait(timeout=8)


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--serial',required=True)
    p.add_argument('--screenshots',type=Path)
    p.add_argument('--reduce-working',action='store_true')
    args=p.parse_args()
    if args.screenshots:args.screenshots.mkdir(parents=True,exist_ok=True)
    run(args.serial,args.screenshots,args.reduce_working)
