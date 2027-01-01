"""Private, durable conditional exits through the production order book and price feeds."""
from fixture import perp_sample
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode

from test_platform import PlatformCase


def leg(trigger, limit=None):
    return {'trigger':str(trigger),'execution':'market'} if limit is None else {'trigger':str(trigger),'execution':'limit','price':str(limit)}


class PositionExits(PlatformCase):
    def setUp(self):
        self.accounts=[]

    def funded(self,name):
        token,uid,_=self.user(name)
        self.credit(token,5000);self.move(token,'futures',5000)
        self.accounts.append((token,uid))
        return token

    def market(self,symbol,price):
        self.f.prices[symbol]=price
        self.wait_for(lambda:self.f.api('/market?venue=perp&symbol='+symbol)['mark']['price']==str(price))

    def risk(self,t,s,cid=None):
        p=dict(symbol=s+'USDT')
        if cid:p['selected']=cid
        return self.f.api('/positions/risk?'+urlencode(p),t)

    def open(self,a,b,s,q,p,leverage=5):
        self.market(s,p)
        self.order(a,'buy',q,p,sym=s,venue='perp',leverage=leverage)
        self.assertEqual(self.order(b,'sell',q,p,sym=s,venue='perp',leverage=5)['state'],'filled')
        return self.risk(a,s)['selected']['id']

    def plan(self,t,s,cid,tp=None,sl=None,working='mark',quantity=None,**extra):
        args=dict(symbol=s,contract=cid,takeProfit=tp,stopLoss=sl,workingType=working,sizeMode='all')
        if quantity is not None:args.update(quantity=quantity,sizeMode='fixed')
        return self.f.cmd(t,'position_exit',**{**args,**extra})

    def history(self,t,**params):
        return self.f.api('/positions/exits?'+urlencode(params),t)

    def tearDown(self):
        with closing(sqlite3.connect(self.f.db)) as db:
            for t,uid in self.accounts:
                for p, in db.execute("SELECT id FROM exit_plans WHERE uid=? AND state='armed'",(uid,)).fetchall():
                    self.f.cmd(t,'cancel_position_exit',id=p)
                for o, in db.execute("SELECT id FROM orders WHERE uid=? AND state='open'",(uid,)).fetchall():
                    self.f.cmd(t,'cancel_order',id=o)
        self.f.mark_times.clear();self.f.prices.update(BTC=60000,ETH=2000,SOL=100,BNB=400)
        super().tearDown()

    def test_triggered_limit_ioc_and_fok_apply_only_to_closeable_quantity(self):
        a,b,book=[self.funded(n) for n in ('ioc-long','fok-short','exit-liquidity')]
        s='BNB';cid=self.open(a,b,s,'2',400)
        fields=dict(sym=s,venue='perp',leverage=5)
        tp={**leg(405,404),'timeInForce':'IOC'}
        sl={**leg(405,406),'timeInForce':'FOK'}
        self.plan(a,s,cid,tp,leg(390),quantity='.6')
        self.plan(b,s,cid,leg(390),sl,quantity='.8')
        self.order(book,'buy','.2',404,**fields)
        self.market(s,405)
        long=self.history(a)['items'][0]
        short=self.history(b)['items'][0]
        self.assertEqual((long['takeProfit']['timeInForce'],long['order']['timeInForce'],long['order']['filled'],long['order']['remaining'],long['order']['state']),('IOC','IOC','0.2','0.4','expired'))
        self.assertEqual((short['leg'],short['stopLoss']['timeInForce'],short['order']['filled'],short['order']['state']),('stopLoss','FOK','0','expired'))
        self.assertEqual(self.risk(a,s,cid)['selected']['closeable'],'1.8')
        self.assertEqual(self.risk(b,s,cid)['selected']['closeable'],'1.8')
        self.market(s,400)
        self.plan(b,s,cid,sl=sl,quantity='.8',expectedLatest=short['id'])
        self.order(book,'sell','.8',405,**fields)
        self.market(s,405)
        filled=self.history(b)['items'][0]['order']
        self.assertEqual((filled['timeInForce'],filled['filled'],filled['state']),('FOK','0.8','filled'))
        self.assertEqual(self.risk(b,s,cid)['selected']['closeable'],'1')
        self.assertEqual(long['stopLoss']['timeInForce'],'IOC')
        self.plan(a,s,cid,tp={**leg(408,407),'timeInForce':'GTX'},expectedLatest=long['id'],want=422)

    def test_mark_limit_respects_reserved_size_and_remains_live_after_a_partial(self):
        a,b,c=[self.funded(n) for n in ('exlong','expeer','exbook')];s='BTC';cid=self.open(a,b,s,'.05',60000)
        fields=dict(sym=s,venue='perp')
        manual=self.order(a,'sell','.02',62000,intent='close',contract=cid,**fields)['id']
        before=self.risk(a,s,cid);p=self.plan(a,s,cid,leg(61000,60950),leg(59000))['id']
        snap=self.risk(a,s,cid)
        self.assertNotEqual(snap['tag'],before['tag']);self.assertEqual(snap['exitPlan']['id'],p)
        self.assertEqual(snap['selected']['pendingClose'],'0.02');self.assertIsNone(self.risk(b,s,cid)['exitPlan'])
        self.order(c,'buy','.01',61050,leverage=5,**fields)
        self.market(s,61000)
        x=self.risk(a,s,cid)['exitPlan'];self.assertEqual((x['state'],x['leg'],x['observedPrice'],x['observedSeq']),('triggered','takeProfit','61000',None))
        order=x['order'];self.assertEqual((order['type'],order['quantity'],order['filled'],order['remaining'],order['state']),('limit','0.03','0.01','0.02','open'))
        self.assertEqual(self.risk(a,s,cid)['selected']['closeable'],'0')
        self.order(c,'buy','.02',60950,leverage=5,**fields)
        child=self.history(a)['items'][0]['order']
        self.assertEqual((child['state'],child['lastFillPrice']),('filled','60950'))
        url='/positions/exits/fills?'+urlencode(dict(plan=p,limit=1))
        page=self.f.api(url,a);latest=page['items'][0]
        self.assertEqual((page['plan'],page['order'],latest['price'],latest['quantity'],latest['role'],latest['amount']),(p,order['id'],'60950','0.02','maker','1219'))
        earlier=self.f.api(url+'&before='+page['next'],a);first=earlier['items'][0]
        self.assertEqual((earlier['next'],first['price'],first['quantity'],first['role'],first['amount']),(None,'61050','0.01','taker','610.5'))
        self.assertLess(int(first['seq']),int(latest['seq']));self.assertLessEqual(first['atMs'],latest['atMs'])
        self.f.api(url,b,want=422);self.f.api(url+'&before=0',a,want=422)
        self.market(s,59000)
        after=self.history(a)['items'];self.assertEqual(len(after),1);self.assertEqual(after[0]['order']['id'],order['id'])
        self.assertEqual(next(o['state'] for o in self.me(a)['orders'] if o['id']==manual),'open')
        self.assertEqual(self.risk(a,s,cid)['selected']['quantity'],'0.02')

    def test_trade_price_reduces_resting_remainder_in_the_same_acknowledgement(self):
        a,b,c,d=[self.funded(n) for n in ('exprinta','exprintb','exprintc','exprintd')];s='SOL';cid=self.open(a,b,s,'2',100)
        self.plan(a,s,cid,leg(105),leg(95),working='contract',quantity='.6')
        self.plan(b,s,cid,sl=leg(105),working='mark',quantity='.1')
        f=dict(sym=s,venue='perp',leverage=5)
        maker=self.order(d,'sell','.4',105,**f)['id']
        ack=self.order(c,'buy','1',105,**f)
        self.assertEqual((ack['state'],ack['filled'],ack['remaining']),('filled','1','0'))
        snap=self.risk(a,s,cid);x=snap['exitPlan'];self.assertEqual((x['state'],x['leg'],x['observedPrice'],x['workingType'],x['order']['filled']),('triggered','takeProfit','105','contract','0.6'))
        with closing(sqlite3.connect(self.f.db)) as db:
            seq,t,ms=db.execute('SELECT seq,created,subsecond_ms FROM fills WHERE sell=?',(maker,)).fetchone()
        self.assertEqual((x['observedSeq'],x['observedMs']),(str(seq),t*1000+ms))
        self.assertEqual((snap['lastTrade']['price'],snap['mark']['price']),('105','100'))
        self.assertGreater(int(snap['lastTrade']['seq']),seq)
        self.assertEqual(self.risk(b,s,cid)['exitPlan']['state'],'armed')
        self.assertEqual(snap['selected']['quantity'],'1.4')

    def test_child_trade_can_trigger_another_accounts_short_take_profit(self):
        a,b,c,d,book=[self.funded(n) for n in ('excasa','excasb','excasc','excasd','excasbook')];s='ETH'
        left=self.open(a,b,s,'.4',2000);right=self.open(c,d,s,'.4',2000)
        self.plan(a,s,left,leg(2010),working='mark',quantity='.1')
        self.plan(d,s,right,leg(1980),leg(2050),working='contract',quantity='.07')
        f=dict(sym=s,venue='perp',leverage=3)
        self.order(book,'buy','.1',1980,**f);self.order(book,'sell','.07',1995,**f)
        self.market(s,2010)
        x=self.history(a)['items'][0];y=self.history(d)['items'][0]
        self.assertEqual((x['observedPrice'],x['order']['filled'],y['side'],y['leg'],y['observedPrice'],y['order']['filled']),('2010','0.1','short','takeProfit','1980','0.07'))
        with closing(sqlite3.connect(self.f.db)) as db:
            source=db.execute('SELECT sell,price FROM fills WHERE seq=?',(y['observedSeq'],)).fetchone()
            self.assertEqual(source,(x['order']['id'],1980*10**8))
            actual=db.execute('SELECT price,quantity FROM fills WHERE buy=?',(y['order']['id'],)).fetchone()
            self.assertEqual(actual,(1995*10**8,7_000_000))

    def test_replacement_replays_scope_controls_and_history_paging(self):
        a,b=self.funded('exowner'),self.funded('exstranger');s='BNB';cid=self.open(a,b,s,'1',400)
        self.f.api('/positions/exits',want=401)
        self.plan(a,s,cid,leg(400),want=422);self.plan(a,s,cid,leg('404.001'),want=422)
        self.plan(a,s,cid,leg(405),quantity='1.0001',want=422)
        self.plan(a,s,cid,leg(405),sizeMode='all',quantity='0.7',want=422)
        self.plan(b,s,cid,leg(410),want=422)
        third=self.funded('exthird');self.plan(third,s,cid,leg(406),want=422)
        nonce=uuid.uuid4().hex
        with ThreadPoolExecutor(max_workers=4) as pool:
            ids=list(pool.map(lambda _:self.plan(a,s,cid,leg(405),leg(395),nonce=nonce)['id'],range(4)))
        self.assertEqual(len(set(ids)),1);old=ids[0];self.plan(a,s,cid,leg(406),nonce=nonce,want=422)
        self.assertIsNone(self.risk(third,s,cid)['exitPlan']);self.f.cmd(b,'cancel_position_exit',id=old,want=422)
        first=self.plan(a,s,cid,leg(408),replace=old)['id']
        self.plan(a,s,cid,leg(409),replace=old,want=422)
        self.f.cmd(a,'cancel_position_exit',id=old,want=422)
        self.f.cmd(a,'cancel_position_exit',id=first)
        self.plan(a,s,cid,sl=leg(390),want=422)
        last=self.plan(a,s,cid,sl=leg(390),expectedLatest=first)['id'];uid=self.me(a)['user']['id']
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=True,reason='条件单冻结验证')
        self.plan(a,s,cid,leg(425),want=403)
        history=self.history(a,limit=2);self.assertEqual([(x['id'],x['state']) for x in history['items']],[(last,'cancelled'),(first,'cancelled')]);self.assertEqual(history['next'],first)
        prior=self.history(a,limit=2,before=first);self.assertEqual((prior['next'],prior['items'][0]['state']),(None,'replaced'))
        self.f.api('/positions/exits?before='+first,b,want=422)
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=False,reason='恢复')
        self.plan(a,s,cid,leg(410),expectedLatest=last);self.f.cmd(self.admin,'user_control',target=uid,field='banned',value=True,reason='条件单封禁验证')
        self.f.api('/positions/exits',a,want=401)
        with closing(sqlite3.connect(self.f.db)) as db:self.assertEqual(db.execute("SELECT COUNT(*) FROM exit_plans WHERE state='armed' AND uid=?",(uid,)).fetchone(),(0,))

    def test_stale_replay_restart_and_no_liquidity_do_not_create_phantom_fills(self):
        a,b=self.funded('exstale'),self.funded('exstaleb');s='SOL';cid=self.open(a,b,s,'1',100)
        self.plan(a,s,cid,sl=leg(96));prev=self.risk(a,s)['mark']['atMs'];original=len(self.me(a)['orders'])
        self.f.mark_times[s]=prev;self.f.prices[s]=95
        self.f.stop();self.f.start();self.assertEqual((self.risk(a,s,cid)['mark']['price'],self.risk(a,s,cid)['exitPlan']['state']),('100','armed'))
        self.f.mark_times.pop(s);self.market(s,95)
        x=self.history(a)['items'][0];self.assertEqual((x['leg'],x['state'],x['observedPrice'],x['order']),('stopLoss','expired','95',None));self.assertIn('对手单',x['reason'])
        self.assertEqual(len(self.me(a)['orders']),original);self.assertEqual(self.risk(a,s,cid)['selected']['quantity'],'1')
        self.f.stop();self.f.start();self.assertEqual(self.history(a)['items'][0]['observedMs'],x['observedMs'])

    def test_partial_protected_market_and_a_rejected_limit_share_one_sample(self):
        a,b,c,book=[self.funded(n) for n in ('exioca','exiocb','exiocc','exiocbook')];s='ETH'
        rejected=self.open(c,b,s,'.3',2000);cid=self.open(a,b,s,'.3',2000)
        self.plan(c,s,rejected,sl=leg(1940,2399))
        self.plan(a,s,cid,leg(2080),leg(1940),quantity='.15')
        self.order(book,'buy','.04',1880,venue='perp',sym=s,leverage=3)
        self.market(s,1900)
        x=self.history(a)['items'][0];bad=self.history(c)['items'][0]
        self.assertEqual((x['leg'],x['observedMs'],x['state']),('stopLoss',bad['observedMs'],'triggered'))
        child=x['order']
        self.assertEqual((child['quantity'],child['filled'],child['remaining'],child['state'],child['price']),('0.15','0.04','0.11','cancelled','1710'))
        self.assertEqual((bad['state'],bad['order']),('expired',None));self.assertIn('10%',bad['reason'])
        remaining=self.risk(a,s,cid)['selected']
        self.assertEqual((remaining['quantity'],remaining['pendingClose'],remaining['closeable']),('0.26','0','0.26'))

    def test_stale_market_refuses_new_exit_and_zero_available_expires_existing_one(self):
        a,b=self.funded('exempty'),self.funded('exemptypeer');s='BNB';cid=self.open(a,b,s,'1',400)
        plan=self.plan(a,s,cid,sl=leg(399))['id']
        self.order(a,'sell','1',430,sym=s,venue='perp',intent='close',contract=cid)
        self.f.stop()
        old=int(time.time()*1000)-130000
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DELETE FROM mark_samples WHERE symbol=?',(s,))
            perp_sample(db,s,old,398*10**8)
        self.f.mark_times[s]=old;self.f.prices[s]=398;self.f.start()
        stale=self.risk(a,s,cid);self.assertFalse(stale['mark']['fresh']);self.assertEqual(stale['exitPlan']['state'],'armed')
        self.plan(a,s,cid,sl=leg(390),replace=plan,want=503)
        self.f.mark_times.pop(s)
        self.wait_for(lambda:self.risk(a,s,cid)['mark']['fresh'])
        expired=self.history(a)['items'][0];self.assertEqual((expired['state'],expired['id'],expired['order']),('expired',plan,None))
        self.assertIn('可平数量为零',expired['reason']);self.assertEqual(self.risk(a,s,cid)['selected']['quantity'],'1')

    def test_same_quote_liquidation_precedes_stop_and_regular_close_retires_plan(self):
        a,b,c=[self.funded(n) for n in ('exriska','exriskb','exriskc')];s='BTC';cid=self.open(a,b,s,'.05',60000,10)
        self.plan(a,s,cid,leg(61000),leg(55000));self.plan(b,s,cid,leg(55000),working='contract')
        self.market(s,54000)
        for owner in (a,b):
            x=self.risk(owner,s,cid)['exitPlan'];self.assertEqual((x['state'],x['leg'],x['order'],x['observedPrice']),('expired',None,None,None));self.assertIn('结算',x['reason'])
        s='BNB';cid=self.open(a,c,s,'1',400);self.plan(a,s,cid,leg(440));self.plan(c,s,cid,leg(360))
        f=dict(sym=s,venue='perp',intent='close',contract=cid)
        self.order(a,'sell','1',402,**f);self.order(c,'buy','1',402,**f)
        self.assertEqual(self.risk(a,s,cid)['exitPlan']['state'],'expired');self.assertEqual(self.risk(c,s,cid)['exitPlan']['state'],'expired')
