"""Exercise an isolated ledger with public Bitget prices. All accounts and fills are disposable."""
from contextlib import closing
from decimal import Decimal, ROUND_CEILING, ROUND_HALF_UP
import argparse
import json
import os
from pathlib import Path
import sqlite3
import subprocess
from unittest.mock import patch

HERE=Path(__file__).resolve().parent
os.environ.setdefault("EXCHANGE_TEST_SERVER",str(HERE.parent/"target/release/exchange-server"))
from fixture import BIN,Instance
from test_platform import PlatformCase
from test_position_leverage import plan, action

SOURCE="bitget-usdt-futures"
PAIRS=("BTC","ETH","SOL","BNB")


def browser(f,account):
    key,cert=f.path/'tls.key',f.path/'tls.crt'
    subprocess.run(['openssl','req','-x509','-newkey','rsa:2048','-nodes','-sha256','-days','1',
                    '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
                    '-keyout',key,'-out',cert],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    payload=dict(flow='sandbox-perp',admin=f.staff['平台管理员'],base=f.base,key=str(key),cert=str(cert),mailbox=str(f.path/'mailbox'),customer=account)
    subprocess.run(['node',HERE/'browser_device_flow.cjs'],input=json.dumps(payload).encode(),timeout=100,check=True)


def run(web):
    with patch.dict(os.environ,EXCHANGE_SANDBOX_PERP_PROVIDER='bitget'),Instance(sandbox=True) as f:
        case=PlatformCase()
        case.sandbox=True
        case.f=f
        assert f.api('/health')['perpetualSource']==SOURCE
        admin=f.api('/login',data=f.staff['平台管理员'])['token']
        a,uid,_=case.user('sandbox-longs')
        b,_,_=case.user('sandbox-shorts')
        for t in [a,b]:
            f.cmd(t,'sandbox_fund')
            case.move(t,'futures',500)
            f.cmd(t,'set_xlan_mode',mode='auto',expected='0')
        for pair in PAIRS:
            market=lambda:f.api('/market?venue=perp&symbol='+pair)
            case.wait_for(lambda:(market()['mark'] or {}).get('fresh'),35)
            data=market()
            mark,index=data['mark'],data['index']
            assert mark['source']==index['source']==data['referenceFeed']['source']==SOURCE
            assert mark['atMs']==index['atMs'] and 0<=data['serverTime']-mark['atMs']<=90000
            with closing(sqlite3.connect(f.db)) as db:
                raw=db.execute('SELECT mark_text,index_text FROM sandbox_bitget_quotes WHERE symbol=? AND observed_ms=?',(pair,mark['atMs'])).fetchone()
            for original,stored in zip(raw,[mark,index]):
                assert Decimal(original).quantize(Decimal('.00000001'),ROUND_HALF_UP)==Decimal(stored['price'])
            for kind in ['venue-mark','venue-index']:
                chart=f.api('/klines?source='+kind+'&symbol='+pair+'USDT&interval=1s&details=true')
                assert chart['reference']['source']==SOURCE and chart['rows']
            f.cmd(admin,'set_trade_fees',venue='perp',symbol=pair,makerPpm=200,takerPpm=500,expected='0')
            price=Decimal(mark['price']).quantize(Decimal('.01'),ROUND_HALF_UP)
            qty=(Decimal('30')/price).quantize(Decimal('.0001'),ROUND_CEILING)
            fields=dict(venue='perp',sym=pair,leverage=5)
            case.order(a,'buy',qty,price,**fields)
            matched=case.order(b,'sell',qty,price,**fields)
            assert Decimal(matched['filled'])==qty
            lot=next(row for row in case.me(a)['contracts'] if row['state']=='open')
            assert lot['symbol']==pair and lot['unrealized'] is not None
            path='/positions/guard?contract='+lot['id']
            q=f.api(path,a)
            assert q['policy']['mode']=='off' and q['risk']['level']=='normal'
            f.cmd(a,'position_guard',contract=lot['id'],mode='auto',cap='5',keepFree='15',stamp=q['policy']['stamp'])
            assert f.api(path,b)['policy']['mode']=='off'
            for target,release in [(3,False),(5,True)]:
                # Price updates invalidate a prior proposal. Read the replacement before submitting again.
                for attempt in range(5):
                    q=plan(f,a,lot['id'],target,release)
                    result=f.cmd(a,'position_leverage',**action(q),want=(200,422))
                    if result.get('target')==target:
                        break
                    assert '已变化' in result.get('error',''),result
                else:
                    raise AssertionError('Unable to confirm against a stable mark')
                assert result['direction']==('remove' if release else 'add')
                assert f.api('/positions/margin?contract='+lot['id'],b)['leverage']==5
                guard=f.api(path,a)
                assert guard['leverage']==target and guard['policy']['remaining']=='5'
            fields.update(intent='close',contract=lot['id'])
            case.order(a,'sell',qty,price,**fields)
            assert Decimal(case.order(b,'buy',qty,price,**fields)['filled'])==qty
            assert case.wallet(a,'futures',field='held')==case.wallet(b,'futures',field='held')==0
            assert not f.api('/positions/guard/settings?active=true',a)['items']
            print(pair,'paired references, charts, 5x open / guard / 3x / 5x / close OK',flush=True)
        # Auto-spending can leave zero XLAN at close. Both sides still earned
        # holding time between opening and closing the four positions.
        drops='/xlan/drops'
        f.cmd(admin,'sandbox_admin_fund')
        budget=Decimal('10.00000001')
        sponsor=case.wallet(admin)
        spot=[case.wallet(t,'spot') for t in (a,b)]
        quote=f.api(drops+'/preview',admin,dict(asset='USDT',budget=str(budget),cap='100000000',hours=1))
        terms=quote['terms']
        assert terms['recipients']==terms['holders']==2
        posting=f.cmd(admin,'xlan_drop_publish',terms=terms,stamp=quote['stamp'])
        case.wait_for(lambda:f.api(drops,a)['items'][0]['state']=='completed')
        shares=[f.api(drops+'/receipts',t)['items'][0] for t in (a,b)]
        for token,prior,share in zip((a,b),spot,shares):
            atomic=int(budget*10**8)*int(share['weight'])//int(terms['totalWeight'])
            assert share['campaign']==posting['id'] and Decimal(share['amount'])*10**8==atomic
            assert case.wallet(token,'spot')==prior+Decimal(share['amount'])
        paid=sum(Decimal(s['amount']) for s in shares)
        assert paid+Decimal(terms['refund'])==budget and case.wallet(admin)==sponsor-paid
        report=f.api('/staff/ledger/audit',admin)
        assert report['leverageAdjustments']==8 and report['dropReceipts']==2 and report['mismatches']==0
        print('Historical XLAN credits verified on four live-price pairs. Paid',paid,'refund',terms['refund'],flush=True)
        last=f.api('/fees/xlan',a)
        assert len(last['items'])==8 and {r['state'] for r in last['items']}=={'spent','earned'}
        f.stop()
        f.env.pop('EXCHANGE_SANDBOX_PERP_PROVIDER')
        f.start()
        assert f.api('/health')['perpetualSource']==SOURCE
        assert f.api('/fees/xlan',a)['items']==last['items']
        assert [f.api(drops+'/receipts',t)['items'][0] for t in (a,b)]==shares
        assert len(f.api('/positions/guard/settings',a)['items'])==len(PAIRS)
        # The first fee on this live-price position qualifies both sides. Neither
        # party gets a retroactive rebate. The closing fee returns to funding.
        f.cmd(admin,'set_vip_program',active=True,version=1,expected='0')
        for token in [a,b]:
            case.move(token,'futures',400)
            f.cmd(token,'set_xlan_mode',mode='earn',expected=f.api('/fees/xlan',token)['revision'])
        market=lambda:f.api('/market?venue=perp&symbol=ETH')
        case.wait_for(lambda:(market()['mark'] or {}).get('fresh'),35)
        snap=market()
        price=Decimal(snap['mark']['price']).quantize(Decimal('.01'),ROUND_HALF_UP)
        qty=(Decimal('5001')/price).quantize(Decimal(snap['rules']['quantityStep']),ROUND_CEILING)
        fields=dict(venue='perp',sym='ETH',leverage=10)
        case.order(a,'buy',qty,price,**fields)
        case.order(b,'sell',qty,price,**fields)
        pos=f.api('/positions/risk?symbol=ETHUSDT',a)['selected']['id']
        funds=[case.wallet(t) for t in (a,b)]
        for t in [a,b]:
            page=f.api('/fees/vip',t)
            assert page['summary']['progress']['level']==1 and page['items'][0]['state']=='counted'
        fields.update(intent='close',contract=pos)
        case.order(a,'sell',qty,price,**fields)
        case.order(b,'buy',qty,price,**fields)
        rebates=[]
        for t,initial,rate in zip((a,b),funds,[200,500]):
            row=f.api('/fees/vip',t)['items'][0]
            atoms=int(qty*price*10**8)*rate//10**6
            returned=Decimal(atoms*5//100)/10**8
            assert row['intent']=='close' and row['state']=='credited' and row['asset']=='USDT'
            assert Decimal(row['basis'])==Decimal(atoms)/10**8 and Decimal(row['amount'])==returned
            assert case.wallet(t)==initial+returned and case.wallet(t,'futures',field='held')==0
            rebates.append(str(returned))
        assert f.api('/staff/ledger/audit',admin)['vipCredits']==2
        print('ETH live-price open and close',str(price*qty),'USDT; maker/taker VIP credits',*rebates,flush=True)
        # Match against the other customer's real reduce-only order followed by
        # that same customer's new resting order. Neither side is funded by this flow.
        for i,symbol in enumerate(PAIRS):
            market=lambda:f.api('/market?venue=perp&symbol='+symbol)
            case.wait_for(lambda:(market()['mark'] or {}).get('fresh'),35)
            mark=Decimal(market()['mark']['price'])
            px=mark.quantize(Decimal('.01'),ROUND_HALF_UP)
            amount=(Decimal('32')/px).quantize(Decimal('.0001'),ROUND_CEILING)
            fields=dict(venue='perp',sym=symbol,leverage=5)
            initial,other=('buy','sell') if i%2==0 else ('sell','buy')
            case.order(a,initial,amount,px,**fields)
            case.order(b,other,amount,px,**fields)
            risk='/positions/risk?symbol='+symbol+'USDT'
            origin=f.api(risk,a)['selected']['id']
            case.order(b,initial,amount,px,contract=origin,intent='close',**fields)
            case.order(b,initial,amount,px,**fields)
            args=dict(contract=origin,leverage=3,bandBps=300)
            reviewed=f.api('/positions/reversals/preview',a,args)
            receipt=f.cmd(a,'position_reverse',contract=origin,terms=reviewed['terms'],stamp=reviewed['stamp'])
            assert receipt['direction']==('short' if initial=='buy' else 'long') and len(receipt['lots'])==1
            new=receipt['lots'][0]['id']
            assert f.api(risk,b)['selected']['id']==new and f.api(risk,a)['selected']['id']==new
            assert Decimal(receipt['quantity'])==amount and receipt['terms']['close']['pnl']=='0'
            assert f.api('/positions/margin?contract='+new,a)['leverage']==3
            assert f.api('/positions/margin?contract='+new,b)['leverage']==5
            for t,side in [(a,initial),(b,other)]:
                case.order(t,side,amount,px,intent='close',contract=new,**fields)
            assert all(f.api(risk,t)['count']==0 and case.wallet(t,'futures',field='held')==0 for t in [a,b])
            print(symbol,'live-price',str(px),'reversed to',receipt['direction'],'size',str(amount),'3x, then both closed',flush=True)
        for who in (a,b):
            pnl=f.api('/positions/pnl?period=7d',who)['totals']
            assert pnl['held']=='0' and pnl['netTransfer']=='900'
            assert Decimal(pnl['closing'])==case.wallet(who,'futures')==Decimal(pnl['pnl'])+900
            assert Decimal(pnl['commission'])>0 and pnl['settled']=='0'
        print('PnL for both accounts reconciles to the wallet after four reversals and closes.',flush=True)
        # Split four funded long/short orders over the same real clock window.
        # Only public price observations come from the external provider.
        from test_twap import instruction,ROOT as twap
        plans={}
        for k,symbol in enumerate(PAIRS):
            price=Decimal(f.api('/market?venue=perp&symbol='+symbol)['mark']['price']).quantize(Decimal('.01'),ROUND_HALF_UP)
            per=(Decimal('15')/price).quantize(Decimal('.0001'),ROUND_CEILING)
            size=per*2
            side,other=('buy','sell') if k%2==0 else ('sell','buy')
            case.order(b,other,size,price,sym=symbol,venue='perp',leverage=5)
            spec=instruction(symbol=symbol,side=side,market='futures',quantity=str(size),price=str(price),leverage=5)
            q=f.api(twap+'/preview',a,spec)
            r=f.cmd(a,'twap',terms=q['terms'],stamp=q['stamp'])
            plans[symbol]=(r['id'],side,other,size,price)
        for symbol,(i,side,other,size,price) in plans.items():
            def status():return f.api(twap+'/events?id='+i,a)
            case.wait_for(lambda:status()['plan']['done']==2,25)
            history=status()
            p=history['plan']
            assert p['state']=='filled' and Decimal(p['filled'])==size and Decimal(p['average'])==price
            assert [e['first'] for e in history['items']]==[2,1]
            assert all(Decimal(e['filled'])==size/2 for e in history['items'])
            lots=[r for r in case.me(a)['contracts'] if r['state']=='open' and r['symbol']==symbol]
            assert len(lots)==2
            for lot in lots:
                for token,direction in [(a,other),(b,side)]:
                    case.order(token,direction,lot['quantity'],price,sym=symbol,venue='perp',leverage=5,intent='close',contract=lot['id'])
            print(symbol,'TWAP',side,size,'at',price,'in 2 IOC fills, both lots closed',flush=True)
        proof=f.api('/staff/ledger/audit',admin)
        assert (proof['twapPlans'],proof['twapOrders'],proof['mismatches'])==(4,8,0)
        assert all(case.wallet(w,'futures',field='held')==0 for w in [a,b])
        # Exercise opt-in withdrawal of all four real-price orders without matching
        # either account against itself or leaving the maker short of collateral.
        before=case.wallet(a,'futures')
        for symbol in PAIRS:
            market=f.api('/market?venue=perp&symbol='+symbol)
            mark=Decimal(market['mark']['price'])
            px=(mark*Decimal('.99')).quantize(Decimal('.01'),ROUND_HALF_UP)
            qty=(Decimal(32)/mark).quantize(Decimal('.0001'),ROUND_CEILING)
            assert case.order(a,'buy',qty,px,venue='perp',sym=symbol,leverage=5)['state']=='open'
        held=case.wallet(a,'futures',field='held')
        control=f.api('/trading/cooling/preview',a,dict(market='futures',days=7))
        assert len(control['items'])==4 and set(v['symbol'] for v in control['items'])==set(PAIRS)
        stop=f.cmd(a,'trade_cooling',terms=control['terms'],stamp=control['stamp'])
        assert Decimal(stop['impact']['release'])==held and held>0
        assert case.wallet(a,'futures')==before and case.wallet(a,'futures',field='held')==0
        case.order(a,'sell',qty,px,venue='perp',sym=symbol,leverage=5,want=403)
        print('Four live-price maker orders withdrawn by a single opt-in period. Released',held,'USDT.',flush=True)
        report=f.api('/staff/ledger/audit',admin)
        assert report['coolingPeriods']==1
        assert report['positionReversals']==4 and report['mismatches']==0
        if web:browser(f,case.user('browser-contracts')[2])
        for check in ['audit-wallets','audit-funding','audit-trade-fees','audit-perp-closes','audit-insurance']:
            f.cli(check)
        case.tearDown()
        f.stop()
        proc=subprocess.run([BIN,'serve-c2c-sandbox'],env=dict(f.env,EXCHANGE_SANDBOX_PERP_PROVIDER='default'),capture_output=True,timeout=10)
        assert proc.returncode and '不能混用' in proc.stderr.decode()
        with closing(sqlite3.connect(f.db)) as db,db:
            db.execute('DROP TRIGGER sandbox_lock_bitget')
            db.execute("UPDATE sandbox_bitget_quotes SET index_text='0.1' WHERE symbol='BTC'")
            db.execute("CREATE TRIGGER sandbox_lock_bitget BEFORE UPDATE ON sandbox_bitget_quotes BEGIN SELECT RAISE(ABORT,'immutable'); END")
        damaged=subprocess.run([BIN,'audit-funding'],env=f.env,capture_output=True,timeout=20)
        assert damaged.returncode and json.loads(damaged.stdout.splitlines()[-1])['referenceDifferences']>0
        print("Provider pin, restart, original precision, funding and wallet checks passed")


if __name__=='__main__':
    args=argparse.ArgumentParser()
    args.add_argument('--web',action='store_true')
    run(args.parse_args().web)
