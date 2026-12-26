"""Observe a real GTD deadline across a restart in a disposable ledger (about 10 minutes)."""
from contextlib import closing
from decimal import Decimal
import json
import sqlite3
import time

from fixture import Instance
from test_platform import PlatformCase


def main():
    c = PlatformCase()
    c.sandbox = True
    with Instance(sandbox=True) as f:
        c.f = f
        a, uid, _ = c.user('到期开仓')
        b, _, _ = c.user('到期对手')
        for t in (a, b):
            f.cmd(t, 'sandbox_fund')
            c.move(t, 'futures', 500)
        def detail(oid):
            return f.api('/orders/receipt?order='+oid, a)['detail']
        started = time.monotonic()
        now = f.api('/market?venue=perp&symbol=SOL')['serverTime']
        end = (now // 1000 + 608) * 1000
        size = dict(sym='SOL', venue='perp', leverage=5)
        dated = dict(size, timeInForce='GTD', goodTillDate=end + 629)
        oid = c.order(a, 'buy', '1', 100, **dated)['id']
        c.order(b, 'sell', '.4', 99, **size)
        with closing(sqlite3.connect(f.db)) as db:
            lot = db.execute("SELECT id FROM contracts WHERE buyer=? AND state='open'", (uid,)).fetchone()[0]
        close = c.order(a, 'sell', '.3', 105, contract=lot, intent='close', **dated)['id']
        print(json.dumps({'startMs':now,'goodTillDate':end,'filled':detail(oid)['filled']},ensure_ascii=False),flush=True)
        time.sleep(10)
        original = detail(oid)
        edit = f.cmd(a, 'amend_order', id=oid, venue='perp', symbol='SOL', wallet='futures',
                     price='99', remaining='0.5',
                     expected={k:original[k] for k in ('quantity','price','remaining','revision')})
        assert edit['id']==oid and edit['goodTillDate']==end
        f.stop()
        f.start()
        assert detail(close)['state']=='open' and detail(oid)['reserve']=='9.9'
        while True:
            delay = (end - time.time_ns() // 1_000_000) / 1000
            if delay <= 0:
                break
            time.sleep(min(delay, 20))
        c.wait_for(lambda: detail(oid)['state']==detail(close)['state']=='expired', seconds=10)
        opened, reduced = detail(oid), detail(close)
        assert opened['expiry']['released']=='9.9' and opened['expiry']['quantity']=='0.5'
        assert reduced['expiry']['released']=='0' and reduced['expiry']['quantity']=='0.3'
        assert opened['expiry']['atMs']>=end and reduced['expiry']['atMs']>=end
        assert len(f.api('/orders/receipt?order='+oid,a)['items'])==1
        assert c.wallet(a,'futures')==Decimal(492) and c.wallet(a,'futures','USDT','held')==8
        quote=f.api('/positions/close-quote',a,dict(contract=lot,quantity='0.4',price='100'))
        assert quote['quantity']=='0.4'
        f.cli('audit-order-deadlines')
        c.tearDown()
        print(json.dumps({'elapsedSeconds':round(time.monotonic()-started,3),'expiryDelayMs':opened['expiry']['atMs']-end,
                          'releasedUsdt':opened['expiry']['released'],'availableToClose':quote['quantity']},ensure_ascii=False))


if __name__=='__main__':
    main()
