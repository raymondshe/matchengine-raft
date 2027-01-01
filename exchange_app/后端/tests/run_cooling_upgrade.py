"""Private-chain migration of orders and debt, real device change, timed review and signed recovery."""
from contextlib import ExitStack,closing
from pathlib import Path
from unittest.mock import patch
from decimal import Decimal as D
import argparse
import sqlite3
import os
import time
import uuid

def run(previous,current):
    os.environ['EXCHANGE_TEST_SERVER']=str(current)
    import fixture
    from run_insurance_settlements import FundedExchange
    from run_ledger_recovery import keys,handoff
    from test_trade_cooling import body,ROOT,KIND
    from test_email_security import new_device
    with ExitStack() as stack:
        with patch.object(fixture,'BIN',previous):
            e=FundedExchange(stack)
            case,f=e.case,e.f
            a,uid,credentials=e.trader('before-cooling',300)
            b,_,_=e.trader('counter',300)
            e.deposit(e.admin,500)
            f.cmd(e.admin,'fund_pool',asset='USDT',quantity='500')
            case.move(a,'margin:ETH',100,source='futures')
            f.cmd(a,'borrow',asset='USDT',symbol='ETH',quantity='30')
            case.wait_for(lambda:(f.api('/market?venue=perp&symbol=SOL')['mark'] or {}).get('fresh'))
            old=e.order(a,'buy',2,100)['id']
            e.order(b,'sell',1,100)
            risk='/positions/risk?symbol=SOLUSDT'
            lot=f.api(risk,a)['selected']['id']
            trade=dict(venue='perp',sym='SOL',leverage=10)
            close=case.order(a,'sell',1,103,**trade,intent='close',contract=lot)
            original=f.cmd(a,'ticket',receipt=dict(type='order',id=old),body='咨询未成交的部分')['id']
            path='/tickets/'+original+'/messages'
            original_card=f.api(path,a)['caseReceipt']['initial']
            money=case.me(a)['wallets']
            f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT COUNT(*) FROM sqlite_schema WHERE name='trade_cooling'").fetchone()==(0,)
            assert 'trade_cooling' not in db.execute("SELECT sql FROM sqlite_schema WHERE name='support_cases'").fetchone()[0]
        f.start()
        assert case.me(a)['wallets']==money
        assert f.api(path,a)['caseReceipt']['initial']==original_card
        assert f.api(ROOT,a)['items']==[]
        def preview(m):return f.api(ROOT+'/preview',a,dict(market=m,days=1))
        q=preview('futures')
        assert q['terms']['impact']['release']=='10' and q['items'][0]['id']==old
        print('Prior 1 SOL held, 1 SOL pending, 30 USDT borrowed, close order and support ticket intact.',flush=True)
        time.sleep(max(0,q['terms']['expiresMs']/1000-time.time())+.1)
        expired=f.api('/command',a,body(q),uuid.uuid4().hex,want=422)
        assert '过期' in expired['error'] and case.me(a)['wallets']==money
        consent=preview('futures')
        previous_device=f.device
        device=new_device()
        login=f.api('/login',data={**credentials,**f.email_proof('device',credentials,device)},device=device)
        f.api(ROOT,a,device=previous_device,want=401)
        a=login['token']
        f.api('/command',a,body(consent),uuid.uuid4().hex,device=device,want=422)
        f.device=device
        live=preview('futures')
        operation=uuid.uuid4().hex
        r=f.api('/command',a,body(live),operation)
        margin=f.api('/command',a,body(preview('margin')),uuid.uuid4().hex)
        assert case.wallet(a,'futures')==190
        assert case.wallet(a,'futures',field='held')==10
        assert f.api('/orders/receipt?order='+close['id'],a)['detail']['state']=='open'
        assert f.api('/orders/receipt?order='+old,a)['detail']['state']=='cancelled'
        tid=f.cmd(a,'ticket',receipt=dict(type=KIND,id=r['id']),body='核对撤单')['id']
        card='/tickets/'+tid+'/messages'
        initial=f.api(card,a)['caseReceipt']['initial']
        # The next device must respect the per-address 45 second resend limit.
        time.sleep(46)
        fresh_device=new_device()
        newer=f.api('/login',data={**credentials,**f.email_proof('device',credentials,fresh_device)},device=fresh_device)['token']
        f.api(ROOT,a,want=401)
        f.device=fresh_device
        a=newer
        assert f.api(ROOT,a)['active']['futures']['id']==r['id']
        assert f.api(ROOT,a)['active']['margin']['id']==margin['id']
        secure=keys(f)
        f.stop()
        handoff(f,*secure)
        assert f.api('/command',a,body(live),operation)==r
        assert f.api(card,a)['caseReceipt']['current']==initial
        assert f.api(path,a)['caseReceipt']['initial']==original_card
        assert f.api(ROOT+'/items?reference='+r['id'],a)['items']==live['items']
        case.order(a,'buy',1,100,want=403,**trade)
        f.cmd(a,'borrow',asset='USDT',symbol='ETH',quantity='1',want=403)
        f.cmd(a,'repay',asset='USDT',symbol='ETH',repayAll=True)
        assert case.me(a)['marginAccount']['assets']['USDT']['principal']=='0'
        f.device=previous_device
        case.order(b,'buy',1,103,**trade,intent='close',contract=lot)
        report=f.api('/staff/ledger/audit',e.admin)
        assert report['coolingPeriods']==2 and report['mismatches']==0
        f.device=fresh_device
        assert case.wallet(a,'futures')==203 and case.wallet(a,'futures',field='held')==0
        assert D(f.api('/positions/pnl',a)['totals']['pnl'])==3
        f.device=previous_device
        for cmd in ['audit-wallets','audit-support','audit-perp-closes','audit-order-limits','audit-isolated-margin']:f.cli(cmd)
        case.tearDown()
        print('Timed expiration, pre/post-device protections, signed restore, two limits, live reduction and loan payoff verified.')

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous',type=Path)
    parser.add_argument('current',type=Path)
    args=parser.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
