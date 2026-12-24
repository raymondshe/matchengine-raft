"""Isolated collateral, position risk and double-entry accounting through the Rust HTTP endpoints."""
from fixture import perp_sample
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode

from test_platform import PlatformCase
from test_position_risk import atoms, money, thresholds


class PositionMargin(PlatformCase):
    sandbox = True

    def user_with_funds(self, label):
        token, uid, _ = self.user(label)
        self.f.cmd(token, 'sandbox_fund')
        self.move(token, 'futures', 900)
        return token, uid

    def deal(self, symbol='BTC', qty='.05', price='60000'):
        a, aid = self.user_with_funds('margin-long')
        b, bid = self.user_with_funds('margin-short')
        self.order(a, 'buy', qty, price, sym=symbol, venue='perp', leverage=10)
        self.assertEqual(self.order(b, 'sell', qty, price, sym=symbol, venue='perp', leverage=5)['state'], 'filled')
        lot = self.f.api('/positions/risk?symbol='+symbol+'USDT',a)['selected']['id']
        return a,aid,b,bid,lot

    def quote(self, t, lot, direction=None, amount=None, want=200):
        query = {'contract':lot}
        if direction is not None: query.update(direction=direction,amount=amount)
        return self.f.api('/positions/margin?'+urlencode(query),t,want=want)

    def submit(self, t, lot, preview, want=200, nonce=None, **override):
        p = preview['proposal']
        return self.f.cmd(t,'position_margin',want=want,nonce=nonce,**{
            'contract':lot,'direction':p['direction'],'amount':p['amount'],'quote':p['quote'],**override})

    def hist(self,t,want=200,**query):
        return self.f.api('/positions/margin/history?'+urlencode(query),t,want=want)

    def put_mark(self,symbol,price):
        self.f.prices[symbol]=float(price)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            last=db.execute('SELECT MAX(observed_ms) FROM mark_samples WHERE symbol=?',(symbol,)).fetchone()[0] or 0
            at=max(last+1,int(time.time()*1000))
            while at>int(time.time()*1000):time.sleep(.002)
            perp_sample(db,symbol,at,atoms(price))

    def test_independent_cash_and_risk_receipts_and_idempotency(self):
        a,aid,b,bid,lot=self.deal()
        foreign,_=self.user_with_funds('margin-outsider')
        first=self.quote(a,lot)
        self.assertEqual((first['margin'],first['free'],first['leverage'],first['initial'],first['maintenance'],first['maxRemove']),('300','600',10,'300','15','0'))
        self.assertEqual(self.quote(b,lot)['leverage'],5)
        self.quote(foreign,lot,want=422); self.quote('',lot,want=401)
        ask=self.quote(a,lot,'add','50')
        lookup={'contract':lot,'quote':ask['proposal']['quote']}
        self.assertIsNone(self.f.api('/positions/margin/receipt',a,data=lookup)['item'])
        self.assertEqual((ask['proposal']['marginAfter'],ask['proposal']['freeAfter']),('350','550'))
        lo,hi=thresholds(atoms('.05'),atoms('60000'),atoms('350'),atoms('600'))
        self.assertEqual(atoms(ask['proposal']['triggerAfter']),lo)
        self.submit(b,lot,ask,want=422)
        self.submit(a,lot,ask,want=422,amount='49')
        nonce=uuid.uuid4().hex
        with ThreadPoolExecutor(5) as conn:
            replies=list(conn.map(lambda _:self.submit(a,lot,ask,nonce=nonce),range(5)))
        self.assertEqual(len({r['id'] for r in replies}),1)
        saved=self.f.api('/positions/margin/receipt',a,data=lookup)['item']
        self.assertEqual((saved['id'],saved['owner'],saved['amount']),(replies[0]['id'],aid,'50'))
        self.assertIsNone(self.f.api('/positions/margin/receipt',b,data=lookup)['item'])
        self.assertIsNone(self.f.api('/positions/margin/receipt',self.admin,data=lookup)['item'])
        self.submit(a,lot,ask,want=422)
        risk=self.f.api('/positions/risk?symbol=BTCUSDT&selected='+lot,b)['selected']
        self.assertEqual((atoms(risk['ownTrigger']),atoms(risk['pairedTrigger'])),(hi,lo))
        self.assertEqual((self.wallet(a,'futures'),self.wallet(a,'futures',field='held')),(550,350))
        self.assertEqual((self.wallet(b,'futures'),self.wallet(b,'futures',field='held')),(300,600))
        self.assertEqual(self.hist(b,contract=lot)['items'],[])
        self.hist(foreign,contract=lot,want=422); self.hist(self.support,scope='platform',want=403)
        audit=self.hist(self.admin,scope='platform',contract=lot)['items'][0]
        self.assertEqual((audit['owner'],audit['id'],audit['marginBefore'],audit['marginAfter']),(aid,replies[0]['id'],'300','350'))
        with closing(sqlite3.connect(self.f.db)) as db:
            moves=db.execute('SELECT uid,free_delta,held_delta FROM movements WHERE ref=?',(audit['id'],)).fetchall()
            self.assertEqual(moves,[(aid,-atoms('50'),atoms('50'))])
        self.f.stop();self.f.start()
        self.assertEqual(self.submit(a,lot,ask,nonce=nonce),replies[0])
        self.assertEqual(len(self.hist(a,contract=lot)['items']),1)
        self.quote(a,lot,'remove','50.00000001',want=422)
        self.submit(a,lot,self.quote(a,lot,'remove','50'))
        self.assertEqual((self.wallet(a,'futures'),self.wallet(a,'futures',field='held')),(600,300))
        h=self.hist(a,contract=lot,limit=1)
        self.assertEqual(h['items'][0]['direction'],'remove')
        self.assertEqual(self.hist(a,contract=lot,before=h['next'])['items'][0]['id'],audit['id'])

    def test_mark_direction_rounding_and_pending_orders_use_only_free_cash(self):
        a,_,b,_,lot=self.deal()
        order=self.order(a,'buy','.01','59400',sym='BTC',venue='perp',leverage=10)['id']
        self.assertEqual(self.quote(a,lot)['maxAdd'],'540.6')
        self.f.cmd(a,'cancel_order',id=order)
        preview=self.quote(a,lot,'add','10')
        try:
            self.put_mark('BTC','62000')
            self.submit(a,lot,preview,want=422)
            self.assertEqual((self.quote(a,lot)['maxRemove'],self.quote(b,lot)['maxRemove']),('90','0'))
            self.submit(a,lot,self.quote(a,lot,'remove','90'))
            self.assertEqual(self.quote(a,lot)['maxRemove'],'0')
            self.assertEqual(self.hist(a,contract=lot)['items'][0]['mark'],'62000')
            self.put_mark('BTC','59999.99')
            q=self.quote(b,lot)
            self.assertEqual((q['initial'],q['maxRemove']),('599.9999','0.0006'))
            self.submit(b,lot,self.quote(b,lot,'remove','0.0006'))
            self.assertEqual(self.quote(b,lot)['maxRemove'],'0')
        finally:
            self.put_mark('BTC','60000')

    def test_partial_close_carried_leverage_and_final_account_balances(self):
        a,_,b,_,lot=self.deal()
        c,_=self.user_with_funds('carried-new')
        self.submit(b,lot,self.quote(b,lot,'add','50'))
        old=self.quote(a,lot,'add','10')
        self.order(a,'sell','.02','60600',sym='BTC',venue='perp',intent='close',contract=lot)
        self.order(c,'buy','.02','60600',sym='BTC',venue='perp',leverage=2)
        self.submit(a,lot,old,want=422)
        self.assertEqual((self.quote(b,lot)['quantity'],self.quote(b,lot)['margin']),('0.03','390'))
        carried=next(p for p in self.f.api('/positions/risk?symbol=BTCUSDT',b)['positions'] if p['id']!=lot)['id']
        self.assertEqual((self.quote(b,carried)['leverage'],self.quote(b,carried)['margin']), (5,'248'))
        self.assertEqual(self.quote(c,carried)['leverage'],2)
        for long,remaining,portion in [(a,lot,'.03'),(c,carried,'.02')]:
            self.order(long,'sell',portion,'60000',sym='BTC',venue='perp',intent='close',contract=remaining)
            self.order(b,'buy',portion,'60000',sym='BTC',venue='perp',intent='close',contract=remaining)
        self.assertEqual([self.wallet(t,'futures',field='held') for t in (a,b,c)],[0,0,0])
        self.assertEqual([self.wallet(t,'futures') for t in (a,b,c)],[912,900,888])
        self.quote(b,lot,want=422)
        self.assertEqual(self.hist(b,contract=lot)['items'][0]['amount'],'50')

    def test_added_collateral_only_protects_the_selected_lot_and_rounds_initial_up(self):
        a,aid,b,bid,old=self.deal('ETH','.2','2000')
        self.order(a,'buy','.2','2000',sym='ETH',venue='perp',leverage=10)
        self.order(b,'sell','.2','2000',sym='ETH',venue='perp',leverage=5)
        lots=self.f.api('/positions/risk?symbol=ETHUSDT',a)['positions']
        covered=next(x['id'] for x in lots if x['id']!=old)
        self.submit(a,covered,self.quote(a,covered,'add','30'))
        try:
            self.put_mark('ETH','1780')
            self.wait_for(lambda:len(self.f.api('/positions/risk?symbol=ETHUSDT',a)['positions'])==1,20)
            self.assertEqual(self.quote(a,covered)['margin'],'70')
            self.quote(a,old,want=422)
            self.assertEqual(self.quote(a,covered)['maxRemove'],'0')
            self.put_mark('ETH','1600')
            self.wait_for(lambda:not self.f.api('/positions/risk?symbol=ETHUSDT',a)['positions'],20)
            self.assertEqual((self.wallet(a,'futures'),self.wallet(b,'futures')),(790,1010))
            self.assertEqual(self.hist(a,contract=covered)['items'][0]['marginAfter'],'70')
        finally:
            self.put_mark('ETH','2000')
        self.order(a,'buy','.0031','2000.02',sym='ETH',venue='perp',leverage=3)
        self.order(b,'sell','.0031','2000.02',sym='ETH',venue='perp',leverage=5)
        lot=self.f.api('/positions/risk?symbol=ETHUSDT',a)['selected']['id']
        try:
            self.put_mark('ETH','2000.02')
            self.assertEqual(self.quote(a,lot)['initial'],'2.06668734')
        finally:
            self.put_mark('ETH','2000')

    def test_legacy_lot_adjustment_and_protected_floor_survive_partial_carry(self):
        a,_,b,_,lot=self.deal()
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DROP TABLE position_margin_terms')
        self.f.start()
        before=self.quote(b,lot)
        self.assertEqual((before['leverage'],before['legacyFloor'],before['maxRemove']),(None,'600','0'))
        self.submit(b,lot,self.quote(b,lot,'add','80'))
        c,_=self.user_with_funds('new-legacy-hedge')
        self.order(a,'sell','.02','60000',sym='BTC',venue='perp',intent='close',contract=lot)
        self.order(c,'buy','.02','60000',sym='BTC',venue='perp',leverage=3)
        slices={p['id']:self.quote(b,p['id']) for p in self.f.api('/positions/risk?symbol=BTCUSDT',b)['positions']}
        self.assertEqual(sorted((s['legacyFloor'],s['maxRemove']) for s in slices.values()),[('240','32'),('360','48')])
        self.f.stop();self.f.start()
        for cid,info in slices.items():
            self.submit(b,cid,self.quote(b,cid,'remove',info['maxRemove']))
            self.assertEqual(self.quote(b,cid)['maxRemove'],'0')
        self.assertEqual(self.wallet(b,'futures',field='held'),600)

    def test_previews_raced_by_freeze_session_switch_and_market_risk(self):
        a,aid,b,_,lot=self.deal('ETH','.2','2000')
        p=self.quote(a,lot,'add','15')
        self.f.cmd(self.admin,'user_control',target=aid,field='frozen',value=True,reason='风控核对')
        self.assertTrue(self.quote(a,lot)['blocked']);self.submit(a,lot,p,want=403)
        self.f.cmd(self.admin,'user_control',target=aid,field='frozen',value=False,reason='允许交易')
        self.f.api('/positions/margin?contract='+lot,a,device=uuid.uuid4().hex,want=401)
        with ThreadPoolExecutor(8) as pool:
            rs=list(pool.map(lambda _:self.submit(a,lot,p,want=(200,422)),range(8)))
        self.assertEqual(sum('id' in r for r in rs),1)
        self.submit(a,lot,self.quote(a,lot,'remove','15'))
        self.submit(a,lot,p,want=422)  # Same margin after reversal, different underlying receipt revision.
        running=self.quote(a,lot,'add','10')
        try:
            self.f.mark_times['ETH']=int(time.time()*1000)-120_000
            with closing(sqlite3.connect(self.f.db)) as db,db:
                db.execute("DELETE FROM mark_samples WHERE symbol='ETH'")
                perp_sample(db,'ETH',self.f.mark_times['ETH'],atoms('2000'))
            self.assertTrue(self.quote(a,lot)['blocked'])
            self.submit(a,lot,running,want=422)
            self.f.mark_times.pop('ETH')
            self.put_mark('ETH','1750')
            self.submit(a,lot,running,want=422)
            self.wait_for(lambda: not self.f.api('/positions/risk?symbol=ETHUSDT',a)['positions'],20)
            self.assertEqual(len(self.hist(a,contract=lot)['items']),2)
        finally:
            self.f.mark_times.pop('ETH',None);self.put_mark('ETH','2000')

    def test_collateral_adjustment_keeps_resting_close_and_executes_existing_limit_take_profit(self):
        a,_,b,_,lot=self.deal('ETH','.2','2000')
        taker,_=self.user_with_funds('limit-exit-bid')
        close=self.order(a,'sell','.05','2100',sym='ETH',venue='perp',intent='close',contract=lot)['id']
        self.f.cmd(a,'position_exit',symbol='ETH',contract=lot,workingType='mark',sizeMode='all',
                   takeProfit={'trigger':'2050','execution':'limit','price':'2040','timeInForce':'IOC'},
                   stopLoss={'trigger':'1900','execution':'market'})
        self.order(taker,'buy','.15','2040',sym='ETH',venue='perp',leverage=5)
        self.submit(a,lot,self.quote(a,lot,'add','30'))
        path='/positions/risk?symbol=ETHUSDT&selected='+lot
        before=self.f.api(path,a)
        self.assertEqual((before['exitPlan']['state'],before['selected']['pendingClose']),('armed','0.05'))
        try:
            self.f.prices['ETH']=2050
            self.wait_for(lambda:self.f.api(path,a)['exitPlan']['state']=='triggered',22)
            result=self.f.api(path,a)
            self.assertEqual((result['exitPlan']['leg'],result['exitPlan']['order']['state'],result['exitPlan']['order']['filled']),
                             ('takeProfit','filled','0.15'))
            self.assertEqual((result['selected']['quantity'],result['selected']['margin'],result['selected']['closeable']),('0.05','17.5','0'))
            self.assertEqual(next(o for o in self.me(a)['orders'] if o['id']==close)['state'],'open')
        finally:
            self.f.prices['ETH']=2000
