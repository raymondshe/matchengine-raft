"""Perpetual GTD orders through the authenticated HTTP API with isolated ledgers."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import sqlite3
import os
import copy
import socket
import subprocess
import time
import uuid
from urllib.error import URLError

from test_platform import PlatformCase
from fixture import BIN


class OrderDeadlines(PlatformCase):
    sandbox = True

    def setUp(self):
        self.actors=[]

    def tearDown(self):
        for token in self.actors:
            for order in self.me(token)['orders']:
                if order['state']=='open':
                    self.f.cmd(token,'cancel_order',id=order['id'])
        super().tearDown()

    def actor(self, nick):
        t, uid, credentials = self.user(nick)
        self.actors.append(t)
        self.f.cmd(t, 'sandbox_fund')
        self.move(t, 'futures', 500)
        return t, uid, credentials

    def order_at(self, token, side='buy', quantity='1', price=100, **extra):
        return self.order(token, side, quantity, price, sym='SOL', venue='perp', leverage=5, **extra)

    def end(self):
        return (int(time.time())+900)*1000

    def report(self, token, oid, want=200):
        return self.f.api('/orders/receipt?order='+oid, token, want=want)

    def amend(self, token, oid, price, left, **kwargs):
        data = self.report(token,oid)['detail']
        return self.f.cmd(token,'amend_order',id=oid,venue='perp',symbol='SOL',wallet='futures',
                          price=str(price),remaining=str(left),
                          expected={k:data[k] for k in ('revision','price','quantity','remaining')},**kwargs)

    def earlier(self, ids, end):
        # Only the test database uses a shortened schedule. The separate wall-clock
        # exercise submits the same HTTP terms and waits out the full ten minutes.
        with closing(sqlite3.connect(self.f.db)) as db, db:
            for oid in ids:
                db.execute('UPDATE order_deadlines SET good_till_ms=? WHERE order_id=?',(end,oid))
                db.execute("""UPDATE commands SET result=json_set(result,'$.goodTillDate',?)
                    WHERE json_extract(result,'$.id')=? AND json_extract(result,'$.timeInForce')='GTD'""",(end,oid))

    def test_market_contract_precision_and_rejected_terms_never_lock_funds(self):
        a,_,_=self.actor('gtd-rules')
        market=self.f.api('/market?venue=perp&symbol=BTC')
        self.assertEqual(market['rules']['goodTillDate'],{'minLeadMs':600000,'precisionMs':1000,'upperBoundMs':253402300799000})
        self.assertEqual(market['rules']['goodTillDate'],self.f.api('/market?venue=spot&symbol=BTC')['rules']['goodTillDate'])
        edge=market['serverTime']//1000*1000+600000
        for value in (None,True,'9999999999999',-1000,edge+999,253402300799000):
            self.order_at(a,timeInForce='GTD',goodTillDate=value,want=422)
        self.order_at(a,timeInForce='GTD',want=422)
        for policy in ('GTC','FOK','IOC','GTX'):
            self.order_at(a,timeInForce=policy,goodTillDate=self.end(),want=422)
        self.order_at(a,kind='market',timeInForce='GTD',goodTillDate=self.end(),want=422)
        self.order(a,'buy','.1',2000,timeInForce='GTD',goodTillDate=edge, want=422)
        self.assertEqual(self.wallet(a,'futures','USDT','held'),0)
        end=253402300798999
        r=self.order_at(a,timeInForce='GTD',goodTillDate=end,price=94)
        self.assertEqual((r['timeInForce'],r['goodTillDate'],r['state']),('GTD',end-999,'open'))
        self.assertEqual(self.me(a)['orders'][0]['time_in_force'],'GTD')
        self.f.cmd(a,'cancel_order',id=r['id'])
        self.assertNotIn('expiry',self.report(a,r['id'])['detail'])
        self.f.cli('audit-order-deadlines')

    def test_partial_fill_amend_in_last_minutes_release_and_private_receipt(self):
        a,uid,_=self.actor('gtd-partial')
        b,_,_=self.actor('gtd-peer')
        end=self.end()
        r=self.order_at(a,timeInForce='GTD',goodTillDate=end+720)
        oid=r['id']
        self.order_at(b,'sell','.4',99)
        case=self.f.cmd(a,'ticket',receipt={'type':'order','id':oid},body='请核对到期余量')['id']
        self.amend(a,oid,99,'.5',goodTillDate=end+1000,want=422)
        shortened=(int(time.time())+3)*1000
        self.earlier([oid],shortened)
        edit=self.amend(a,oid,99,'.5')
        self.assertEqual((edit['id'],edit['timeInForce'],edit['goodTillDate'],edit['reserveAfter']),(oid,'GTD',shortened,'9.9'))
        self.wait_for(lambda:self.report(a,oid)['detail']['state']=='expired')
        report=self.report(a,oid)
        d=report['detail']
        self.assertEqual((d['filled'],d['remaining'],d['reserve'],d['expiry']['quantity'],d['expiry']['released']),('0.4','0.5','0','0.5','9.9'))
        self.assertGreaterEqual(d['expiry']['atMs'],shortened)
        self.assertEqual([(x['price'],x['role']) for x in report['items']],[('100','maker')])
        self.assertLess(report['items'][0]['atMs'],shortened)
        self.assertEqual(self.wallet(a,'futures'),Decimal(492))
        self.report(b,oid,422)
        self.report('',oid,401)
        self.assertEqual(self.f.api('/orders/history',a)['items'][0],{k:v for k,v in d.items() if k!='hasPrevention'})
        snap=self.f.api('/tickets/'+case+'/messages',a)['caseReceipt']
        self.assertEqual(snap['initial']['goodTillDate'],end)
        self.assertEqual(snap['current']['expiry'],d['expiry'])
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT uid,free_delta,held_delta FROM movements WHERE ref=? AND reason='合约限价委托按时到期'",(oid,)).fetchall(),[(uid,990000000,-990000000)])
        self.f.cli('audit-order-deadlines')

    def test_restart_drains_overdue_open_and_reduce_before_first_trade(self):
        a,_,_=self.actor('gtd-restart')
        b,_,_=self.actor('gtd-restart-peer')
        c,_,_=self.actor('gtd-restart-other')
        self.order_at(a,quantity='.5')
        self.order_at(b,'sell','.5')
        lot=self.me(a)['contracts'][0]['id']
        k=dict(timeInForce='GTD',goodTillDate=self.end())
        opening=self.order_at(b,'sell','.2',101,**k)['id']
        reducing=self.order_at(a,'sell','.3',102,intent='close',contract=lot,**k)['id']
        self.f.stop()
        try:
            self.earlier([opening,reducing],int(time.time())*1000)
        finally:
            self.f.start()
        self.assertEqual(self.report(b,opening)['detail']['expiry']['released'],'4.04')
        expiry=self.report(a,reducing)['detail']['expiry']
        self.assertEqual((expiry['quantity'],expiry['released']),('0.3','0'))
        self.assertEqual(self.f.api('/positions/close-quote',a,dict(contract=lot,quantity='.5',price='100'))['quantity'],'0.5')
        self.assertEqual(self.order_at(c,quantity='.2',price=104,timeInForce='FOK')['filled'],'0')
        self.assertEqual(self.wallet(a,'futures','USDT','held'),10)
        self.f.cli('audit-order-deadlines')

    def test_manual_completion_self_trade_and_frozen_orders_leave_no_timer_refund(self):
        a,uid,_=self.actor('gtd-terminal')
        b,_,_=self.actor('gtd-final-peer')
        k=dict(timeInForce='GTD',goodTillDate=self.end())
        filled=self.order_at(a,'sell','.1',102,**k)['id']
        self.order_at(b,'buy','.1',103)
        stp=self.order_at(a,'sell','.1',103,**k)['id']
        taker=self.order_at(a,quantity='.1',price=104,selfTradePreventionMode='EXPIRE_BOTH',**k)
        frozen=self.order_at(a,'buy','.1',92,**k)['id']
        self.f.cmd(self.admin,'user_control',target=uid,field='frozen',value=True,reason='核对仓位')
        for oid,state in [(filled,'filled'),(stp,'expired_in_match'),(taker['id'],'expired_in_match'),(frozen,'cancelled')]:
            info=self.report(a,oid)['detail']
            self.assertEqual(info['state'],state)
            self.assertNotIn('expiry',info)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT SUM(active) FROM order_deadlines WHERE owner=?',(uid,)).fetchone()[0],0)
        self.f.cli('audit-order-deadlines')

    def test_concurrent_idempotent_submission_and_ordered_deadline_book(self):
        a,_,_=self.actor('gtd-retry')
        b,_,_=self.actor('gtd-retry-peer')
        key=uuid.uuid4().hex
        body=dict(kind='order',venue='perp',symbol='SOL',side='sell',price='101',quantity='.2',type='limit',
                  leverage=5,timeInForce='GTD',goodTillDate=self.end())
        with ThreadPoolExecutor(8) as e:
            replies=list(e.map(lambda _:self.f.api('/command',a,body,key),range(12)))
        self.assertEqual(len({x['id'] for x in replies}),1)
        first=replies[0]['id']
        self.assertEqual(self.f.api('/orders/receipt',a,body,key)['item'],replies[0])
        second=self.order_at(a,'sell','.1',102,timeInForce='GTD',goodTillDate=self.end())['id']
        self.earlier([first],int(time.time())*1000)
        taken=self.order_at(b,quantity='.1',price=103,timeInForce='FOK')
        self.assertEqual((taken['filled'],self.report(a,second)['items'][0]['price']),('0.1','102'))
        self.wait_for(lambda:self.report(a,first)['detail']['state']=='expired')
        self.assertEqual(self.report(a,first)['items'],[])
        self.f.cli('audit-order-deadlines')

    def test_shortened_time_worker_race_private_history_and_admin_settlement(self):
        a,_,_=self.actor('gtd-scope')
        b,_,_=self.actor('gtd-race')
        oid=self.order_at(a,'sell','.25',103,timeInForce='GTD',goodTillDate=self.end())['id']
        end=(int(time.time())+2)*1000
        self.earlier([oid],end)
        def attempt(i):
            while time.time_ns()//1000000<end:
                time.sleep(.004)
            if i%2:
                return self.order_at(b,'buy','.25',103,timeInForce='IOC')['filled']
            return self.report(a,oid)['detail']['filled']
        with ThreadPoolExecutor(12) as pool:
            self.assertEqual(list(pool.map(attempt,range(24))),['0']*24)
        self.wait_for(lambda:self.report(a,oid)['detail']['state']=='expired')
        row=next(o for o in self.f.api('/staff/orders',self.admin) if o['id']==oid)
        self.assertEqual((row['good_till_ms'],row['expired_quantity'],row['expiry_release']),(end,'0.25','5.15'))
        self.f.api('/staff/orders',b,want=403)
        self.assertFalse(any(o['id']==oid for o in self.f.api('/orders/history',b)['items']))
        self.f.cli('audit-order-deadlines')

    def test_reconciliation_detects_changed_deadline_missing_record_and_released_quantity(self):
        a,_,_=self.actor('gtd-evidence')
        oid=self.order_at(a,price=98,timeInForce='GTD',goodTillDate=self.end())['id']
        self.earlier([oid],int(time.time())*1000)
        self.wait_for(lambda:self.report(a,oid)['detail']['state']=='expired')
        self.f.cli('audit-order-deadlines')
        # Reconciliation is read-only. Alter a separate copy for each discrepancy.
        for i,statement in enumerate(("UPDATE order_deadlines SET good_till_ms=good_till_ms-1000 WHERE order_id=?",
                "DELETE FROM order_deadlines WHERE order_id=?",
                "UPDATE order_deadlines SET released=released+1 WHERE order_id=?",
                "UPDATE order_deadlines SET expired_quantity=expired_quantity+1 WHERE order_id=?")):
            path=self.f.path/('expiry-audit-'+str(i)+'.sqlite3')
            with closing(sqlite3.connect(self.f.db)) as src, closing(sqlite3.connect(path)) as dest,dest:
                src.backup(dest)
                dest.execute(statement,(oid,))
            audit=subprocess.run([BIN,'audit-order-deadlines'],env={**os.environ,'EXCHANGE_DB':str(path)},
                                 capture_output=True,text=True)
            self.assertNotEqual(audit.returncode,0,statement)

    def test_two_processes_settle_an_owners_backlog_before_spending_the_returned_collateral(self):
        a,uid,_=self.actor('gtd-two-services')
        with ThreadPoolExecutor(12) as writers:
            ids=list(writers.map(lambda _:self.order_at(a,quantity='.1',price=94,timeInForce='GTD',goodTillDate=self.end())['id'],range(146)))
        with socket.socket() as sock:
            sock.bind(('127.0.0.1',0))
            addr='127.0.0.1:'+str(sock.getsockname()[1])
        second=copy.copy(self.f)
        second.base='http://'+addr
        other=subprocess.Popen([BIN,'serve-c2c-sandbox'],env={**self.f.env,'EXCHANGE_SANDBOX_BIND':addr},
                               stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            def ready():
                self.assertIsNone(other.poll())
                try:return second.api('/health')['status']=='ok'
                except URLError:return False
            self.wait_for(ready)
            self.earlier(ids,int(time.time())*1000)
            body={'kind':'transfer','from':'futures','to':'funding','quantity':'500','asset':'USDT'}
            nonce=uuid.uuid4().hex
            with ThreadPoolExecutor(2) as clients:
                replies=list(clients.map(lambda srv:srv.api('/command',a,body,nonce),(self.f,second)))
            self.assertEqual(replies[0],replies[1])
            self.assertEqual(self.wallet(a,'funding'),1000)
            with closing(sqlite3.connect(self.f.db)) as db:
                self.assertEqual(db.execute("SELECT COUNT(*),SUM(free_delta) FROM movements WHERE uid=? AND reason='合约限价委托按时到期'",(uid,)).fetchone(),(146,146*188000000))
            self.f.cli('audit-order-deadlines')
        finally:
            other.terminate()
            other.wait(timeout=10)
