"""Replay the old service's actual mark history, pending observation and funded account."""
import argparse
import socket
import sqlite3
import subprocess
import time
from contextlib import closing
from pathlib import Path
from urllib.parse import urlencode

import fixture
from test_platform import PlatformCase


def run(previous, current):
    original = fixture.BIN
    case = PlatformCase()
    try:
        fixture.BIN = previous
        with fixture.Instance(legacy_lan=True) as f:
            case.f = f
            customer, _, _ = case.user('before-reference-switch')
            case.credit(customer, 200)
            case.move(customer, 'futures', 150)
            market = '/market?venue=perp&symbol=SOL'
            case.wait_for(lambda: f.api(market)['mark'])
            order = case.order(customer, 'buy', '.5', 100, sym='SOL', venue='perp', leverage=5)['id']
            alert = f.cmd(customer, 'price_alert', source='venue-mark', symbol='SOLUSDT',
                          interval='1m', condition='above', value='140', frequency='repeat')['id']
            before = case.me(customer)['wallets']
            receipt_path = '/orders/receipt?order='+order
            old_receipt = f.api(receipt_path, customer)['detail']
            with socket.socket() as port:
                port.bind(('127.0.0.1',0))
                other = {**f.env, 'EXCHANGE_BIND':'127.0.0.1:'+str(port.getsockname()[1])}
            denied = subprocess.run([current,'serve-lan'],env=other,capture_output=True,text=True,timeout=12)
            assert denied.returncode and '独占账本' in denied.stderr
            f.stop()
            with closing(sqlite3.connect(f.db)) as db:
                rows = db.execute("SELECT observed_ms,price FROM mark_samples WHERE symbol='SOL' ORDER BY observed_ms").fetchall()
                # A genuine legacy service could also have committed a pending mark before shutdown.
                at = max(rows[-1][0]+1, time.time_ns()//1_000_000)
                db.execute("INSERT INTO perp_risk_waiting_marks(symbol,observed_ms,price,received_ms,retry_ms) VALUES('SOL',?,?,?,0)",
                           (at,99*10**8,at))
                db.commit()
            f.perp_reference_reply = lambda: (451, {})
            f.prices['SOL'] = 135
            fixture.BIN = current
            f.start()
            assert f.api(receipt_path,customer)['detail'] == old_receipt
            assert case.me(customer)['wallets'] == before
            case.wait_for(lambda: f.api(market)['referenceFeed']['status']=='restricted')
            def history(source):
                return f.api('/klines?'+urlencode(dict(source=source,symbol='SOLUSDT',interval='1s',details='true')))
            case.wait_for(lambda: history('venue-mark')['asOf'] == at)
            assert f.api(market)['mark'] is None and f.api(market)['index'] is None
            assert not history('venue-index')['rows']
            assert history('venue-mark')['reference']['legacyThroughMs']==at
            assert history('venue-margin-mark')['rows'][-1][4]=='135'
            with closing(sqlite3.connect(f.db)) as db:
                assert db.execute("SELECT observed_ms,price FROM mark_samples WHERE symbol='SOL' ORDER BY observed_ms").fetchall()==rows+[(at,99*10**8)]
                assert db.execute('SELECT source FROM price_alerts WHERE id=?',(alert,)).fetchone()==('venue-margin-mark',)
            old = subprocess.run([previous,'serve-lan'],env=other,capture_output=True,text=True,timeout=8)
            assert old.returncode and '账本' in old.stderr
            f.stop()
            f.perp_reference_reply = None
            f.perp_prices['SOL'], f.index_prices['SOL'] = 104, 113
            f.start()
            case.wait_for(lambda: (f.api(market)['index'] or {}).get('price')=='113')
            assert history('venue-mark')['rows'][-1][4]=='104'
            assert f.api(receipt_path,customer)['detail']==old_receipt
            assert case.me(customer)['wallets']==before
            f.cli('audit-wallets')
            f.cli('audit-funding')
            print('Legacy rows, queued mark, alert, funded order and wallets retained. Old writers fenced. Independent new quotes accepted.')
    finally:
        fixture.BIN = original


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous', type=Path)
    parser.add_argument('current', type=Path)
    args=parser.parse_args()
    run(args.previous.resolve(),args.current.resolve())
