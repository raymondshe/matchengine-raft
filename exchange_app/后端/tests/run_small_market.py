"""Disposable trading balances with actual public spot ticks, including a separate net-amount calculation."""
import os
from decimal import Decimal as D, localcontext, ROUND_DOWN
from pathlib import Path
from unittest.mock import patch

HERE=Path(__file__).resolve().parent
os.environ.setdefault('EXCHANGE_TEST_SERVER',str(HERE.parent/'target/release/exchange-server'))
from fixture import Instance
from test_small_exchange import Small,HISTORY
from run_ledger_recovery import handoff,keys


def live_start(service):
    service.env.pop('INDEX_ORIGIN',None)
    start(service)


start=Instance.start
UNIT=D('0.00000001')


def main():
    case=Small()
    try:
        case.setUp()
        f=case.f
        inventory={'USDT':'900','BTC':'0.009','ETH':'0.4','BNB':'1.5'}
        prices={'USDT':D(1)}
        for symbol in ['ETH','BTC','BNB','SOL']:
            tick=f.api('/market?venue=spot&symbol='+symbol)
            assert tick['mark']['fresh']
            prices[symbol]=D(tick['mark']['price'])
        for asset,quantity in inventory.items():
            case.stock(quantity,asset)
        done=[]
        for i,target in enumerate(inventory):
            token,_,_=case.user('public-small-'+target)
            f.cmd(token,'sandbox_trade_assets')
            f.cmd(token,'sandbox_fund')
            rows={}
            for source,price in prices.items():
                if source==target:continue
                quantity=(D(i+2)/price).quantize(UNIT,ROUND_DOWN)
                rows[source]=format(quantity,'f')
            case.fund(token,rows)
            q=case.preview(t=token,target=target)
            assert len(q['items'])==4
            total=fee=D(0)
            for x in q['items']:
                amount=D(x['pay'])
                assert D(rows[x['asset']])==amount
                raw=amount*D(x['fromPrice'])/D(x['toPrice'])
                net=(raw*D('0.98')).quantize(UNIT,ROUND_DOWN)
                charge=raw.quantize(UNIT,ROUND_DOWN)-net
                assert D(x['receive'])==net and D(x['fee'])==charge
                total+=net
                fee+=charge
            assert D(q['receive'])==total and D(q['fee'])==fee
            previous=case.wallet(case.admin,'convert_inventory',target)
            r=case.submit(q,t=token)
            assert case.wallet(token,'spot',target)==total
            assert all(case.wallet(token,'spot',source)==0 for source in rows)
            assert case.wallet(case.admin,'convert_inventory',target)==previous-total
            done.append((token,r))
            print('Four sources into',target,'net',format(total,'f'),'fee',format(fee,'f'),flush=True)
        page=f.api(HISTORY+'?scope=platform&limit=2',case.admin)
        last=f.api(HISTORY+'?scope=platform&limit=2&before='+page['next'],case.admin)
        assert page['items']+last['items']==[r for _,r in reversed(done)] and last['next'] is None
        case.audit(4)
        secured=keys(f)
        f.stop()
        handoff(f,*secured)
        for token,r in done:
            assert f.api(HISTORY,token)['items']==[r]
        case.audit(4)
        case.tearDown()
        print('Sixteen exchanges, platform pagination, inventory, private histories and signed handoff verified.')
    finally:
        case.doCleanups()


if __name__=='__main__':
    with localcontext() as ctx,patch.object(Instance,'start',live_start):
        ctx.prec=64
        main()
