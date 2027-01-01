"""Public *prices* only. All balances, orders, matching and settlement stay on a temporary loopback ledger."""
from decimal import Decimal as D, ROUND_CEILING
from urllib.parse import urlsplit
import time
from fixture import Instance
from test_platform import PlatformCase
from test_grid import ROOT,spec

STEPS={'BTC':'0.00001','ETH':'0.0001','BNB':'0.001','SOL':'0.001'}

def run():
    with Instance(sandbox=True) as f:
        assert urlsplit(f.base).hostname=='127.0.0.1' and f.api('/health')['mode']=='c2c-sandbox'
        f.stop()
        f.env.pop('INDEX_ORIGIN')
        started=int(time.time()*1000)
        f.start()
        case=PlatformCase()
        case.f=f
        a,_,_=case.user('public-grid')
        b,_,_=case.user('public-counter')
        admin=f.api('/login',data=f.staff['平台管理员'])['token']
        for t in a,b:
            f.cmd(t,'sandbox_fund')
            f.cmd(t,'sandbox_trade_assets')
            case.move(t,'spot',400)
        for idx,(sym,step) in enumerate(STEPS.items()):
            def market():return f.api('/market?venue=spot&symbol='+sym)
            def ready():
                row=market()
                mark=row.get('mark') or {}
                return mark.get('fresh') and mark.get('atMs',0)>started
            case.wait_for(ready,40)
            m=market()
            mark=D(m['mark']['price'])
            x=(mark*D('.90')).quantize(D('.01'))
            y=(mark*D('1.10')).quantize(D('.01'))
            qty=(D('25')/mark).quantize(D(step),ROUND_CEILING)
            for who in a,b:case.move(who,'spot',3*qty,sym)
            f.cmd(admin,'set_trade_fees',venue='spot',symbol=sym,makerPpm=500,takerPpm=1000,expected='0')
            start=[case.wallet(a,'spot',c) for c in ['USDT',sym]]
            spacing='arithmetic' if idx%2==0 else 'geometric'
            q=f.api(ROOT+'/preview',a,spec(symbol=sym,lower=str(x),upper=str(y),quantity=str(qty),spacing=spacing))
            terms=q['terms']
            layout=terms['layout']
            assert layout['pivot']==2 and D(terms['mark'])>0
            created=f.cmd(a,'spot_grid',terms=terms,stamp=q['stamp'])
            i=created['id']
            def view():return f.api(ROOT+'/events?id='+i,a)['plan']
            def hit(cell):
                h=view()['heads'][cell-1]
                assert h['state']=='open'
                r=case.order(b,'sell' if h['side']=='buy' else 'buy',h['quantity'],h['price'],sym=sym)
                assert r['filled']==h['quantity']
            # Complete a buy-first and a sell-first pair, including both replenishments.
            for n,cell in enumerate([2,2,3,3],start=5):
                hit(cell)
                case.wait_for(lambda:view()['orders']==n)
            p=view()
            assert p['completed']==2 and p['totals']['paired']==p['totals']['net']
            assert f.cmd(a,'grid_stop',id=i)['count']==4
            for k,c,expected in zip(range(2),['USDT',sym],['quote','base']):
                assert case.wallet(a,'spot',c)==start[k]+D(p['totals']['net'][expected])
                assert case.wallet(a,'spot',c,'held')==0
            print(sym,terms['mark'],spacing,qty,p['totals']['paired'],flush=True)
        audit=f.api('/staff/ledger/audit',admin)
        assert (audit['spotGrids'],audit['gridOrders'],audit['mismatches'])==(4,32,0)
        for cmd in ['audit-wallets','audit-spot-settlements','audit-trade-fees','audit-order-limits']:
            f.cli(cmd)

if __name__=='__main__':run()
