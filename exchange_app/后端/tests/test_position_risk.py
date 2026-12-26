"""Account-scoped position snapshots, fixed-point trigger prices and actual paired settlement."""
from fixture import perp_sample
import sqlite3
import time
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode

from test_platform import PlatformCase

S = 10**8
def atoms(s): return int(Decimal(s)*S)
def money(n): return format(Decimal(n)/S,'f')
def pnl(q,e,p):
    value=q*(p-e)
    return (1 if value>=0 else -1)*(abs(value)//S)

def thresholds(q,e,long_margin,short_margin):
    # The continuous root differs by less than two settlement atoms. Exhaustively
    # check the neighboring price atoms using the engine's integer settlement rule.
    delta=(3*S+q-1)//q+3
    left=200*(q*e-long_margin*S)//(199*q)
    right=200*(q*e+short_margin*S)//(201*q)
    lower=[m for m in range(max(1,left-delta),left+delta+1)
           if long_margin+pnl(q,e,m)<=q*m//(200*S)]
    upper=[m for m in range(max(1,right-delta),right+delta+1)
           if short_margin-pnl(q,e,m)<=q*m//(200*S)]
    return (max(lower) if lower else None, min(upper) if upper else None)

class PositionRisk(PlatformCase):
    def snap(self,t='',sym='BTC',want=200,**params):
        return self.f.api('/positions/risk?'+urlencode(dict(symbol=sym+'USDT',**params)),t,want=want)

    def funded(self,label):
        t,uid,_=self.user(label)
        self.credit(t,3000);self.move(t,'futures',3000)
        return t,uid

    def deal(self,a,b,q,p,sym='BTC',la=10,lb=5):
        self.order(a,'buy',q,p,sym=sym,venue='perp',leverage=la)
        self.assertEqual(self.order(b,'sell',q,p,sym=sym,venue='perp',leverage=lb)['state'],'filled')

    def test_partial_close_carry_and_the_other_owners_chart(self):
        a,ai=self.funded('riskbuyer');b,bi=self.funded('riskseller');c,ci=self.funded('riskreplacement')
        self.deal(a,b,'.05',60000)
        snap=self.snap(a);lot=snap['selected'];cid=lot['id']
        self.assertEqual((snap['count'],lot['side'],lot['quantity'],lot['margin'],lot['closeable']),(1,'long','0.05','300','0.05'))
        lower,upper=thresholds(atoms('.05'),atoms('60000'),atoms('300'),atoms('600'))
        self.assertEqual((atoms(lot['ownTrigger']),atoms(lot['pairedTrigger'])),(lower,upper))
        self.assertEqual(lot['valuation'],dict(pnl='0',riskEquity='300',maintenance='15',ownTriggered=False,pairedTriggered=False))
        short=self.snap(b)
        self.assertEqual((short['selected']['side'],short['selected']['ownTrigger'],short['selected']['pairedTrigger']),('short',lot['pairedTrigger'],lot['ownTrigger']))
        self.assertEqual(self.snap(c,selected=cid)['selected'],None)
        self.assertTrue({ai,bi,ci}.isdisjoint(v for v in lot.values() if isinstance(v,str)))
        self.assertTrue(self.snap(a,known=snap['tag']).get('unchanged'))
        self.assertNotIn('unchanged',self.snap(c,known=snap['tag']))
        self.snap('',want=401);self.snap(c,before=cid,want=422);self.snap(a,sym='XRP',want=422)
        opts=dict(venue='perp',sym='BTC',contract=cid,intent='close')
        close=self.order(a,'sell','.02',60500,**opts)['id']
        pending=self.snap(a,selected=cid)
        self.assertEqual((pending['selected']['pendingClose'],pending['selected']['closeable']),('0.02','0.03'))
        self.assertEqual(self.snap(b)['selected']['closeable'],'0.05')
        self.order(c,'buy','.01',60500,venue='perp',sym='BTC',leverage=5)
        partial=self.snap(a,selected=cid)['selected']
        self.assertEqual((partial['quantity'],partial['margin'],partial['pendingClose'],partial['closeable']),('0.04','240','0.01','0.03'))
        paired=self.snap(b,selected=cid,known=short['tag'])
        self.assertNotEqual(short['revision'],paired['revision'])
        self.assertEqual((paired['count'],paired['selected']['quantity']),(2,'0.04'))
        carry=next(r for r in paired['positions'] if r['id']!=cid)
        self.assertEqual((carry['side'],carry['entry'],carry['margin'],carry['quantity']),('short','60500','115','0.01'))
        self.f.cmd(a,'cancel_order',id=close)
        self.assertEqual(self.snap(a)['selected']['closeable'],'0.04')
        self.order(a,'sell','.04',60600,**opts)
        self.order(b,'buy','.04',60600,**opts)
        self.assertEqual(self.snap(a,selected=cid)['count'],0)
        last=self.snap(b,selected=cid)
        self.assertEqual((last['count'],last['selected'],last['positions'][0]['id']),(1,None,carry['id']))
        self.assertEqual(self.wallet(a,'futures',field='held'),0)

    def test_paging_scope_frozen_and_cancelled_session(self):
        a,ai=self.funded('riskpager');b,_=self.funded('riskpeer')
        for price in ('100','100.01','100.02','100.03'):
            self.deal(a,b,'.1',price,'SOL')
        page=self.snap(a,'SOL',limit=2)
        self.assertEqual([p['entry'] for p in page['positions']],['100.03','100.02'])
        pinned=page['selected']['id']
        self.deal(a,b,'.1','100.04','SOL')
        older=self.snap(a,'SOL',limit=2,before=page['next'],selected=pinned)
        self.assertEqual([p['entry'] for p in older['positions']],['100.01','100'])
        self.assertEqual(older['selected']['id'],pinned);self.assertIsNone(older['next'])
        self.snap(a,'BTC',before=page['next'],want=422)
        self.snap(a,'SOL',limit=101,want=422)
        self.f.cmd(self.admin,'user_control',target=ai,field='frozen',value=True,reason='只读持仓核对')
        self.assertTrue(self.snap(a,'SOL')['frozen'])
        self.f.cmd(self.admin,'user_control',target=ai,field='banned',value=True,reason='持仓会话核对')
        self.snap(a,'SOL',want=401)

    def test_reduce_only_orders_cannot_trade_through_an_accepted_trigger(self):
        a,_=self.funded('riskcloseowner');b,_=self.funded('riskclosepeer')
        c,_=self.funded('riskclosebidder')
        self.deal(a,b,'.09',2000,'ETH')
        cid=self.snap(a,'ETH')['selected']['id']
        options=dict(sym='ETH',venue='perp',intent='close',contract=cid)
        old=self.order(a,'sell','.02',1840,**options)['id']
        try:
            # Exercise the interval between committing a fresh sample and the worker settling it.
            self.f.prices['ETH']=1800
            with closing(sqlite3.connect(self.f.db)) as db,db:
                perp_sample(db,'ETH',int(time.time()*1000),atoms('1800'))
            self.order(a,'sell','.01',1840,want=422,**options)
            bid=self.order(c,'buy','.01',1840,sym='ETH',venue='perp',leverage=2)
            self.assertEqual((bid['state'],bid['filled']),('open','0'))
            self.wait_for(lambda:self.snap(a,'ETH',selected=cid)['selected'] is None)
            parent=next(o for o in self.me(a)['orders'] if o['id']==old)
            self.assertEqual(parent['state'],'cancelled')
            with closing(sqlite3.connect(self.f.db)) as db:
                self.assertEqual(db.execute("SELECT COUNT(*) FROM fills WHERE buy=? OR sell=?",
                                            (old,old)).fetchone(),(0,))
                forced=db.execute("SELECT f.price,f.quantity FROM fills f JOIN perp_liquidations l ON l.fill_seq=f.seq WHERE f.buy=? AND l.origin=?",(bid['id'],cid)).fetchall()
            self.assertEqual(self.wallet(a,'futures',field='held'),0)
            if forced:
                self.assertEqual(forced,[(atoms('1840'),atoms('.01'))])
                self.assertEqual(self.wallet(c,'futures',field='held'),Decimal('9.2'))
            else:
                # Risk settlement can precede acceptance of this new bid.
                self.f.cmd(c,'cancel_order',id=bid['id'])
                self.assertEqual(self.wallet(c,'futures',field='held'),0)
        finally:
            self.f.prices['ETH']=2000

    def test_short_price_gap_settles_at_bankruptcy_using_posted_collateral(self):
        long,_=self.funded('riskgaplong');short,_=self.funded('riskgapshort')
        self.deal(long,short,'4',100,'SOL',2,10)
        lot=self.snap(short,'SOL')['selected']
        self.assertEqual((lot['side'],lot['margin']),('short','40'))
        self.assertLess(Decimal(lot['ownTrigger']),Decimal('125.5'))
        self.assertEqual(self.snap(long,'SOL')['selected']['pairedTrigger'],lot['ownTrigger'])
        try:
            self.f.prices['SOL']='125.5'
            self.wait_for(lambda:self.snap(short,'SOL')['mark']['price']=='125.5')
            # This class also leaves earlier SOL lots open. The same price may clear
            # them in several bounded writer transactions before reaching this lot.
            self.wait_for(lambda:self.snap(short,'SOL')['count']==0)
            for user,available in ((long,3040),(short,2960)):
                history=next(r for r in self.me(user)['contracts'] if r['id']==lot['id'])
                self.assertEqual((history['state'],history['exit'],history['pnl']),('liquidated','110','40'))
                self.assertEqual(self.wallet(user,'futures',field='held'),0)
                self.assertEqual(self.wallet(user,'futures'),available)
        finally:
            self.f.prices['SOL']=100

    def test_other_reduce_orders_keep_their_covered_quantity_after_a_partial_close(self):
        long,_=self.funded('riskreslong');short,_=self.funded('riskresshort');bidder,_=self.funded('riskresbid')
        self.deal(long,short,'.05',60000)
        cid=self.snap(long)['selected']['id']
        close=dict(sym='BTC',venue='perp',intent='close',contract=cid)
        a=self.order(long,'sell','.02',60500,**close)['id']
        b=self.order(long,'sell','.01',60900,**close)['id']
        old=self.order(short,'buy','.015',59000,**close)['id']
        new=self.order(short,'buy','.03',58900,**close)['id']
        self.order(bidder,'buy','.01',60500,sym='BTC',venue='perp',leverage=5)
        carried=self.snap(short,selected=cid)['selected']
        self.assertEqual((carried['quantity'],carried['pendingClose'],carried['closeable']),('0.04','0.015','0.025'))
        states={o['id']:o['state'] for o in self.me(short)['orders']}
        self.assertEqual((states[old],states[new]),('open','cancelled'))
        self.order(bidder,'buy','.01',60450,sym='BTC',venue='perp',leverage=5)
        self.order(long,'sell','.01',60450,**close)
        left=self.snap(long,selected=cid)['selected']
        self.assertEqual((left['quantity'],left['pendingClose'],left['closeable']),('0.03','0.02','0.01'))
        orders={o['id']:o for o in self.me(long)['orders']}
        self.assertEqual([(orders[k]['state'],orders[k]['remaining']) for k in (a,b)],[('open','0.01'),('open','0.01')])
        for owner,oid in ((long,a),(long,b),(short,old)):
            self.f.cmd(owner,'cancel_order',id=oid)

    def test_already_triggered_fill_settles_before_order_acknowledgement(self):
        long,_=self.funded('riskfilllong');short,_=self.funded('riskfillshort')
        self.wait_for(lambda:self.snap(long,'ETH')['mark']['price']=='2000')
        self.deal(long,short,'.1',1800,'ETH',2,10)
        self.assertEqual(self.snap(short,'ETH')['count'],0)
        history=self.me(short)['contracts'][0]
        self.assertEqual((history['entry'],history['state'],history['exit'],history['pnl']),('1800','liquidated','1980','18'))
        self.assertEqual(self.wallet(long,'futures'),3018)
        self.assertEqual(self.wallet(short,'futures'),2982)

    def test_migration_dirty_bounds_and_actual_sample_trigger(self):
        a,ai=self.funded('markrisklong');b,_=self.funded('markriskshort')
        sym='BNB';self.deal(a,b,'1',400,sym,10,5)
        old=self.snap(a,sym);cid=old['selected']['id']
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            # A pre-index ledger already contains the open bilateral lot and held collateral.
            for kind,name in db.execute("SELECT type,name FROM sqlite_schema WHERE name GLOB 'position_*' AND type IN ('trigger','view','table') ORDER BY CASE type WHEN 'trigger' THEN 0 WHEN 'view' THEN 1 ELSE 2 END").fetchall():
                db.execute(f'DROP {kind} "{name}"')
            db.execute('DELETE FROM mark_samples WHERE symbol=?',(sym,))
            t=int(time.time()*1000)-120000
            perp_sample(db,sym,t,atoms('350'))
        self.f.mark_times[sym]=t
        self.f.start()
        try:
            stale=self.snap(a,sym)
            self.assertFalse(stale['mark']['fresh']);self.assertIsNone(stale['selected']['valuation'])
            self.assertEqual(stale['selected']['ownTrigger'],old['selected']['ownTrigger'])
            self.assertEqual(self.wallet(a,'futures',field='held'),40)
            with closing(sqlite3.connect(self.f.db)) as db:
                ready,low,high=db.execute('SELECT ready,long_price,short_price FROM position_risk_bounds WHERE id=?',(cid,)).fetchone()
                self.assertEqual((ready,low,high),(1,atoms(old['selected']['ownTrigger']),atoms(old['selected']['pairedTrigger'])))
                db.execute('UPDATE contracts SET long_margin=long_margin+1 WHERE id=?',(cid,))
                self.assertEqual(db.execute('SELECT ready FROM position_risk_bounds WHERE id=?',(cid,)).fetchone(),(0,))
                self.assertEqual(self.snap(a,sym)['selected']['margin'],'40')
                db.rollback()
            self.f.prices[sym]=money(low+1);self.f.mark_times.pop(sym,None)
            self.wait_for(lambda:self.snap(a,sym)['mark']['price']==money(low+1))
            safe=self.snap(a,sym)['selected']
            self.assertFalse(safe['valuation']['ownTriggered'])
            self.f.prices[sym]=money(low)
            self.wait_for(lambda:self.snap(a,sym)['count']==0,34)
            history=next(r for r in self.me(a)['contracts'] if r['id']==cid)
            self.assertEqual((history['state'],atoms(history['exit'])),('liquidated',low))
            self.assertEqual(self.wallet(a,'futures',field='held'),0)
            self.assertEqual(self.wallet(b,'futures',field='held'),0)
            self.assertNotEqual(self.snap(a,sym)['revision'],stale['revision'])
            with closing(sqlite3.connect(self.f.db)) as db:
                self.assertEqual(db.execute('SELECT COUNT(*) FROM position_risk_bounds WHERE id=?',(cid,)).fetchone(),(0,))
        finally:
            self.f.mark_times.pop(sym,None);self.f.prices[sym]=400
