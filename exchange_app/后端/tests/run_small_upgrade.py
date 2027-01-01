"""Real prior writer, private ERC20/ETH transfers, BSC fixture inventory, full recovery and trading."""
import argparse
import os
import time
import uuid
from contextlib import ExitStack, closing
from decimal import Decimal as D
from pathlib import Path
import sqlite3
from unittest.mock import patch


def run(previous,current):
    os.environ['EXCHANGE_TEST_SERVER']=str(current)
    import fixture
    from native_fixture import NativeFixture
    from run_insurance_settlements import FundedExchange
    from test_small_exchange import Small,HISTORY,KIND,body
    from run_ledger_recovery import keys,handoff
    from test_ledger_recovery import command
    with ExitStack() as stack:
        with patch.object(fixture,'BIN',previous):
            lab=FundedExchange(stack)
            f=lab.f
            node=NativeFixture(f)
            stack.callback(node.close)
            test=Small()
            test.sandbox=False
            lab.case=test
            test.f,test.admin=f,lab.admin
            a,uid,_=test.user('small-before')
            test.a,test.uid=a,uid
            b,_,_=test.user('small-maker')
            lab.deposit(a,115)
            test.move(a,'futures',100)
            for t in (lab.admin,b):
                addr=lab.deposit(t,100)
                tx=lab.node.send_asset('ETH',addr,'1')
                lab.node.finalize()
                f.verify(t,'ERC20',tx)
            test.move(b,'futures',100)
            test.move(b,'spot','0.1','ETH')
            address=node.assign(test,lab.admin,'BSC','dealer-small')
            tx=node.create('BSC',address,10**18,auto=False)
            assert f.verify(lab.admin,'BSC',tx)['amount']=='1'
            test.stock('1','BNB')
            test.stock('1','ETH')
            test.wait_for(lambda:all((f.api('/market?venue=spot&symbol='+s)['mark'] or {}).get('fresh') for s in ('ETH','BNB')))
            pair={'from':'USDT','to':'ETH','payWallet':'funding','receiveWallet':'spot'}
            quote=f.api('/convert/quote',a,dict(pair=pair,unit='from',amount='5'))
            old=f.cmd(a,'convert_accept',quote=quote['id'],proof=quote['proof'])
            assert old['receive']=='0.0024975'
            thread=f.cmd(a,'ticket',receipt={'type':'convert','id':old['id']},body='请核对旧版闪兑')['id']
            path='/tickets/'+thread+'/messages'
            original=f.api(path,a)['caseReceipt']['initial']
            test.move(a,'spot',10)
            maker=test.order(b,'sell','0.01',2000)['id']
            test.order(a,'buy','0.003',2000)
            assert test.wallet(a,'spot','ETH')==D('0.0054975')
            assert test.wallet(a,'spot')==4
            assets=[test.me(t)['wallets'] for t in [a,b,lab.admin]]
            f.stop()
        assert test.sql("SELECT COUNT(*) FROM sqlite_schema WHERE name='small_batches'")==[(0,)]
        for cmd in ('audit-wallets','audit-convert'):
            assert command(f,cmd)['mismatches']==0
        f.start()
        assert f.api(HISTORY,a)['items']==[]
        assert [test.me(t)['wallets'] for t in [a,b,lab.admin]]==assets
        assert f.api(path,a)['caseReceipt']['initial']==original
        assert f.api('/convert/fills/'+old['id'],a)['fill']['receive']==old['receive']
        assert test.sql("SELECT state,remaining FROM orders WHERE id=?",(maker,))==[('open',700000)]
        expired=test.preview()
        before=test.snapshot()
        time.sleep(max(0,expired['expiresMs']/1000-time.time()+.05))
        assert '过期' in test.submit(expired,want=422)['error']
        assert test.snapshot()==before
        q=test.preview()
        nonce=uuid.uuid4().hex
        trade=test.submit(q,nonce=nonce)
        assert trade['receive']=='0.03673775',trade['receive']
        tid=f.cmd(a,'ticket',receipt={'type':KIND,'id':trade['id']},body='核对升级后的小额兑换')['id']
        test.audit(1)
        secured=keys(f)
        f.stop()
        handoff(f,*secured)
        assert f.api('/convert/requests/receipt',a,body(q),nonce)['item']==trade
        assert test.submit(q,nonce=nonce)==trade
        assert f.api(path,a)['caseReceipt']['initial']==original
        assert f.api('/tickets/'+tid+'/messages',a)['caseReceipt']['current']['amount']==trade['receive']
        assert f.api(HISTORY+'?reference='+trade['items'][0]['fill'],a)['items']==[trade]
        assert test.options()['nextMs']==trade['nextMs']
        test.move(a,'futures',trade['receive'],'BNB',source='spot')
        f.cmd(lab.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=200,takerPpm=500,expected='0')
        f.cmd(a,'set_perp_bnb_fee',enabled=True,expected='0')
        test.wait_for(lambda:(f.api('/market?venue=perp&symbol=SOL')['mark'] or {}).get('fresh'))
        lab.order(a,'buy',1,100)
        lab.order(b,'sell',1,100)
        lot=f.api('/positions/risk?symbol=SOLUSDT',a)['selected']['id']
        for t,side in ((a,'sell'),(b,'buy')):
            test.order(t,side,1,100,venue='perp',sym='SOL',leverage=10,contract=lot,intent='close')
        assert test.wallet(a,'futures','BNB')==D('0.03664775')
        assert test.wallet(a,'futures',field='held')==0
        f.cmd(b,'cancel_order',id=maker)
        assert test.wallet(b,'spot','ETH',field='held')==0
        test.audit(1)
        for check in ('audit-trade-fees','audit-perp-closes','audit-spot-settlements'):
            f.cli(check)
        test.tearDown()
        print('Old 5 USDT conversion, 0.003 ETH spot trade, open order and support intact. Expired quote refused. Two sources netted 0.03673775 BNB, restored, paid 0.00009 BNB for two perpetual fills. Zero held or missing entries.')


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous',type=Path)
    parser.add_argument('current',type=Path)
    args=parser.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
