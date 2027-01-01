"""Exercise the released H5 and staff clients with isolated browser profiles and an Anvil ledger."""
import base64
import json
import os
import sqlite3
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from threading import Event
from contextlib import ExitStack, closing
from pathlib import Path

HERE = Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER', str(HERE.parent / 'target/release/exchange-server'))

from fixture import Instance
from run_ethereum_deposits import funded_recipient, check_receipts
from run_spot_order_lists import fund_from_chain
from run_insurance_settlements import FundedExchange
from test_c2c_payees import ROOT, change, save
from statement_fixture import verify_balances, verify_trades


def match_history(exchange, owner, buyer, peer):
    f, case = exchange.f, exchange.case
    f.cmd(exchange.admin, 'set_trade_fees', venue='spot', symbol='ETH',
          makerPpm=500, takerPpm=1000, expected='0')
    case.move(owner, 'spot', '0.02', 'ETH')
    partial = case.order(owner, 'sell', '0.02', 2000)['id']
    for qty in ('0.003', '0.007'):
        case.order(buyer, 'buy', qty, 2000)
    f.cmd(owner, 'cancel_order', id=partial)
    for token in (owner, peer):
        case.move(token, 'futures', 20)
    exchange.order(owner, 'buy', 1, 100)
    exchange.order(peer, 'sell', 1, 100)
    lot = case.me(owner)['contracts'][0]['id']
    close = dict(venue='perp', sym='SOL', leverage=10, intent='close', contract=lot)
    settlement = case.order(owner, 'sell', '0.5', 102, **close)['id']
    case.order(peer, 'buy', '0.5', 102, **close)
    return dict(partial=partial, settlement=settlement)


def main():
    with ExitStack() as stack:
        exchange = FundedExchange(stack)
        f = exchange.f
        customer = funded_recipient(exchange, 'browser-device')
        check_receipts(exchange, customer)
        seller_account = funded_recipient(exchange, 'browser-chart-seller')
        check_receipts(exchange, seller_account)
        seller = seller_account['user']
        buyer, _, _ = exchange.case.user('browser-chart-buyer')
        exchange.deposit(buyer, 50)
        f.cmd(seller, 'transfer', asset='ETH', quantity='0.02', **{'from': 'funding', 'to': 'spot'})
        exchange.case.move(buyer, 'spot', 50)
        exchange.case.order(seller, 'sell', '0.01', 2000)
        exchange.case.order(buyer, 'buy', '0.01', 2000)
        history = match_history(exchange, customer['user'], buyer, seller)
        proceeds_user,proceeds_uid,proceeds_account=exchange.case.user('signed-browser-oco')
        exchange.deposit(proceeds_user,300)
        exchange.case.move(proceeds_user,'spot',300)
        exchange.case.move(seller,'spot','.04','ETH')
        exchange.case.order(seller,'sell','.04',1990)
        method = save(f, customer['user'], change('wechat', fields={'qr': 'wxp://BrowserDeviceQA'}))
        qr = f.api(ROOT + '/' + method['id'] + '/qr', customer['user'])
        picture = f.path / 'receipt.png'
        picture.write_bytes(base64.b64decode(qr['base64'], validate=True))
        local = stack.enter_context(Instance(sandbox=True))
        key, cert = f.path / 'loopback.key', f.path / 'loopback.crt'
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-sha256', '-days', '1',
                        '-subj', '/CN=localhost', '-addext', 'subjectAltName=DNS:localhost,IP:127.0.0.1',
                        '-keyout', key, '-out', cert], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        downloads=f.path/'statement-downloads'
        downloads.mkdir()
        match_signals=f.path/'list-matches';match_signals.mkdir()
        matcher,_,_=exchange.case.user('browser-list-resize-counterparty')
        fund_from_chain(exchange.case,exchange.node,matcher,'ETH','.1');exchange.case.move(matcher,'spot','.1','ETH')
        existing_address=f.cmd(matcher,'address',network='ERC20')['address']
        f.verify(matcher,'ERC20',exchange.transfer(existing_address,200));exchange.case.move(matcher,'spot',200)
        payload = dict(listMatches=str(match_signals),base=f.base, lan=local.base, key=str(key), cert=str(cert), picture=str(picture), statementDir=str(downloads),
                       mailbox=str(f.path / 'mailbox'), lanMailbox=str(local.path / 'mailbox'),
                       customer=customer['credentials'], uid=customer['uid'], history=history, proceeds=proceeds_account,
                       admin=f.staff['平台管理员'], support=f.staff['客服坐席'], lanSupport=local.staff['客服坐席'])
        stopped=Event()
        def match_adjusted_list():
            for flag,side,quantity,price in [('fixed-placed','sell','.02',1980),('fixed-resized','sell','.03',1980),('fixed-armed','buy','.025',2200)]:
                deadline=time.monotonic()+230
                while not (match_signals/flag).exists():
                    if stopped.wait(.1):return
                    assert time.monotonic()<deadline,flag
                fill=exchange.case.order(matcher,side,quantity,price);assert fill['filled']==quantity.replace('.','0.',1)
        with ThreadPoolExecutor(max_workers=1) as pool:
            worker=pool.submit(match_adjusted_list)
            try:
                subprocess.run(['node', HERE / 'browser_device_flow.cjs'],input=json.dumps(payload).encode(),check=True,timeout=300)
            finally:stopped.set()
            worker.result(timeout=15)
        ledger_file,=downloads.glob('exchange-ledger-*.csv')
        trade_file,=downloads.glob('exchange-trades-*.csv')
        ledger_rows=verify_balances(ledger_file.read_bytes(),customer['uid'])
        trade_rows=verify_trades(trade_file.read_bytes(),customer['uid'],history)
        print('Signed browser downloaded',ledger_rows,'reconciled wallet entries and',trade_rows,'actual fills',flush=True)
        f.api('/auth/session', customer['user'], want=401)
        with closing(sqlite3.connect(f.db.as_uri() + '?mode=ro', uri=True)) as db:
            assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='spot' AND asset='ETH'",(proceeds_uid,)).fetchone()==(6_493_500,0)
            assert db.execute("SELECT count(*) FROM spot_proceeds_cancel_reports").fetchone()==(1,)
            assert db.execute("SELECT count(*) FROM spot_list_reductions WHERE owner=?",(proceeds_uid,)).fetchone()==(2,)
            rows = dict(db.execute("SELECT wallet,free FROM wallets WHERE uid=? AND asset='ETH'", (customer['uid'],)))
            assert rows['spot'] == 3_500_000 and rows['funding'] == 8_000_001, rows
            assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='spot' AND asset='USDT'",
                              (customer['uid'],)).fetchone() == (1_999_000_000, 0)
            assert db.execute('SELECT frozen,banned FROM users WHERE id=?', (customer['uid'],)).fetchone() == (0, 0)
        for audit in ['audit-wallets', 'audit-c2c', 'audit-support', 'audit-device-activity',
                      'audit-spot-settlements', 'audit-perp-closes', 'audit-trade-fees','audit-spot-lists','audit-cancel-orders']:
            f.cli(audit)
        print('Browser balances and nine ledger audits reconciled', flush=True)


if __name__ == '__main__':
    main()
