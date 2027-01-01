"""Exercise real spot orders on signed, disposable ledgers. No prefabricated fills."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from decimal import Decimal as D
import sqlite3
import time
import uuid
from urllib.parse import urlencode
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service

ROOT='/orders/grid'
def spec(**changes):
    return dict(dict(symbol='ETH',spacing='arithmetic',lower='1800',upper='2200',quantity='0.01',
                     grids=4,rounds=2,seconds=3600,stop=None,take=None),**changes)
def accept(q):return dict(kind='spot_grid',terms=q['terms'],stamp=q['stamp'])

class Grid(ExpressCase):
    sandbox=True

    def setUp(self):
        super().setUp()
        self.a,self.uid,self.creds=self.user('grids')
        self.b,self.other,_=self.user('outside')
        for t in (self.a,self.b):
            self.f.cmd(t,'sandbox_fund')
            self.f.cmd(t,'sandbox_trade_assets')
            self.move(t,'spot',300)
            self.move(t,'spot','.1','ETH')
        self.wait_for(lambda:(self.f.api('/market?venue=spot&symbol=ETH')['mark'] or {}).get('fresh'))

    def quote(self,t=None,want=200,**fields):
        return self.f.api(ROOT+'/preview',t or self.a,spec(**fields),want=want)

    def submit(self,q=None,key=None,t=None,want=200,**fields):
        return self.f.api('/command',t or self.a,accept(q or self.quote(t,**fields)),key or uuid.uuid4().hex,want=want)

    def detail(self,i,t=None,want=200,**extra):
        return self.f.api(ROOT+'/events?'+urlencode(dict(extra,id=i)),t or self.a,want=want)

    def view(self,i):return self.detail(i)['plan']

    def get(self,t=None,want=200,**extra):
        return self.f.api(ROOT+'?'+urlencode(extra),t or self.a,want=want)

    def stop(self,i,t=None,want=200):
        return self.f.cmd(t or self.a,'grid_stop',id=i,want=want)

    def wait_count(self,i,n):
        self.wait_for(lambda:self.view(i)['orders']>=n)
        p=self.view(i)
        self.assertEqual(p['orders'],n)
        return p

    def audit(self,n,k):
        data=self.f.api('/staff/ledger/audit',self.admin)
        self.assertEqual((data['spotGrids'],data['gridOrders'],data['mismatches']),(n,k,0),data)
        for name in ['audit-wallets','audit-trade-fees','audit-order-limits','audit-support','audit-spot-settlements']:
            self.f.cli(name)

    def test_round_trip_partial_buy_and_actual_fee_ledger(self):
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol='ETH',expected='0',makerPpm=500,takerPpm=1000)
        self.f.cmd(self.a,'set_xlan_mode',expected='0',mode='earn')
        q=self.quote()
        l=q['terms']['layout']
        self.assertEqual((l['pivot'],l['buyQty'],l['base'],l['quote']),(2,'0.0101','0.02','37.37'))
        key=uuid.uuid4().hex
        r=self.submit(q,key)
        i=r['id']
        self.assertEqual(self.wallet(self.a,'spot',field='held'),D('37.37'))
        self.assertEqual(self.wallet(self.a,'spot','ETH','held'),D('.02'))
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol='ETH',expected=q['terms']['fees']['revision'],makerPpm=0,takerPpm=0)
        self.order(self.b,'sell','.005',1900)
        p=self.view(i)
        self.assertEqual((p['orders'],p['heads'][1]['remaining'],p['completed']),(4,'0.0051',0))
        self.order(self.b,'sell','.0051',1900)
        leg=self.wait_count(i,5)['heads'][1]
        self.assertEqual((leg['side'],leg['price'],leg['quantity']),('sell','2000','0.01'))
        self.order(self.b,'buy','.01',2000)
        p=self.wait_count(i,6)
        self.assertEqual(p['completed'],1)
        both=dict(quote='0.8',base='0.00009495',bnbFee='0')
        self.assertEqual(p['totals'],dict(paired=both,net=both))
        for x in self.detail(i)['items']:
            d=self.f.api('/orders/receipt?order='+x['order'],self.a)['detail']
            self.assertEqual(d['grid'],dict(id=i,cell=x['cell'],leg=x['leg']))
            self.assertEqual(d['filled'],x['filled'])
        self.assertEqual(self.submit(q,key),r)
        self.assertEqual(self.stop(i)['count'],4)
        self.assertEqual(self.wallet(self.a,'spot'),D('300.8'))
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.10009495'))
        self.assertGreater(self.wallet(self.a,asset='XLAN'),0)
        self.assertEqual(self.wallet(self.a,'spot',field='held'),0)
        self.audit(1,6)

    def test_real_two_writer_restart_completion_and_pages(self):
        q=self.quote(grids=2,lower='1900',upper='2100')
        key=uuid.uuid4().hex
        with second_service(self.f) as peer:
            with ThreadPoolExecutor(2) as pool:
                a,b=pool.map(lambda f:f.api('/command',self.a,accept(q),key),[self.f,peer])
            self.assertEqual(a,b)
            i=a['id']
            self.order(self.b,'sell','.01',1900)
            self.wait_count(i,3)
            self.order(self.b,'buy','.01',2000)
            self.wait_count(i,4)
        self.f.stop()
        self.f.start()
        for side,price,n in [('sell',1900,5),('buy',2000,5),('buy',2100,6),('sell',2000,7),('buy',2100,8),('sell',2000,8)]:
            self.order(self.b,side,'.01',price)
            self.wait_count(i,n)
        self.wait_for(lambda:self.view(i)['state']=='completed')
        p=self.view(i)
        self.assertEqual((p['orders'],p['open'],p['completed'],p['totals']['paired']['quote']),(8,0,4,'4'))
        self.assertEqual(self.wallet(self.a,'spot'),304)
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.1'))
        for t,scope in [(self.a,'mine'),(self.admin,'platform')]:
            cursor={};ids=[]
            while True:
                page=self.detail(i,t,limit=3,scope=scope,**cursor)
                ids.extend(x['order'] for x in page['items'])
                if page['next'] is None:break
                cursor={'before':page['next']}
            self.assertEqual(len(set(ids)),8)
            self.assertEqual(len(ids),8)
        self.audit(1,8)

    def test_bad_quotes_capacity_permissions_and_retire_nonce(self):
        self.f.api(ROOT,want=401)
        for t in self.support,self.admin:
            self.quote(t,want=403)
            self.get(t,want=403)
        for f in [dict(lower='1999.99',upper='2000.01'),dict(quantity='.001'),dict(quantity='1'),dict(quantity='.01001'),dict(stop='1800'),dict(take='2199'),dict(grids=33),dict(rounds=101),dict(upper='100'),dict(seconds=1),dict(lower='1899.999'),dict(symbol='XLAN')]:
            self.quote(want=422,**f)
        q=self.quote(spacing='geometric')
        for k,v in [('rounds',30),('lower','1400'),('quantity','0.05')]:
            bad=deepcopy(q);bad['terms']['spec'][k]=v
            self.submit(bad,want=422)
        self.submit(q,t=self.b,want=422)
        key=uuid.uuid4().hex
        self.assertEqual(self.f.api(ROOT+'/resolve',self.a,accept(q),key)['status'],'abandoned')
        self.submit(q,key,want=409)
        key=uuid.uuid4().hex
        a=self.submit(q,key);i=a['id']
        self.assertEqual(self.f.api(ROOT+'/resolve',self.a,accept(q),key)['item'],a)
        self.submit(q,want=422)
        self.quote(want=422)
        self.get(self.support,scope='platform',want=403)
        self.get(self.b,scope='mine',uid=self.uid,want=403)
        self.detail(i,self.b,want=422)
        self.stop(i,self.b,want=422)
        self.assertEqual(self.get(self.admin,uid=self.uid,scope='platform',symbol='ETH',active='true')['items'][0]['id'],i)
        self.stop(i)
        self.stop(i,want=422)
        self.audit(1,4)

    def test_one_cell_cancel_no_new_leg_and_stop_card(self):
        i=self.submit()['id']
        oid=self.view(i)['heads'][1]['order']
        self.order(self.b,'sell','.005',1900)
        self.f.cmd(self.a,'amend_order',id=oid,quantity='.004',price='1800',want=422)
        self.f.cmd(self.a,'cancel_order',id=oid)
        p=self.view(i)
        self.assertEqual((p['heads'][1]['state'],p['open'],p['heldQuote']),('cancelled',3,'18'))
        self.assertEqual((p['totals']['net']['quote'],p['totals']['net']['base']),('-9.5','0.005'))
        tid=self.f.cmd(self.a,'ticket',receipt=dict(type='spot_grid',id=i),body='核实网格执行')['id']
        path='/tickets/'+tid+'/messages'
        self.assertIsNone(self.f.api(path,self.support)['caseReceipt'])
        self.f.cmd(self.support,'claim_ticket',id=tid)
        self.assertEqual(self.stop(i)['count'],3)
        card=self.f.api(path,self.support)['caseReceipt']['current']
        self.assertEqual((card['state'],card['open'],card['grids'],card['amount']),('stopped',0,4,'0.01'))
        self.assertFalse(set(card)&{'owner','totals','orders','balance','nonce','terms'})
        self.assertEqual(self.wallet(self.a,'spot'),D('290.5'))
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.105'))
        self.audit(1,4)

    def test_bound_crossing_survives_rapid_reversal_and_restart(self):
        i=self.submit(stop='1700',take='2300')['id']
        self.f.stop()
        # Simulate two adopted samples while no worker runs. The first must win.
        with closing(sqlite3.connect(self.f.db)) as c:
            ms=int(time.time()*1000)
            c.executemany("INSERT INTO spot_reference_samples VALUES('ETH',?,?)",[(ms-1,2300*10**8),(ms,2000*10**8)])
            c.commit()
        self.f.start()
        self.wait_for(lambda:self.view(i)['state']=='protected')
        p=self.view(i)
        self.assertEqual((p['hit']['price'],p['reason'],p['cancelled']),('2300','触及上界停止价',4))
        self.assertEqual(self.wallet(self.a,'spot'),300)
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.1'))
        self.audit(1,4)

    def test_rollback_and_only_stop_on_owner_restriction(self):
        q=self.quote()
        bad=self.order(self.b,'sell','.01',1800)['id']
        self.submit(q,want=422)
        self.f.cmd(self.b,'cancel_order',id=bad)
        self.assertEqual(self.get()['items'],[])
        with closing(sqlite3.connect(self.f.db)) as c:
            c.execute("CREATE TRIGGER grid_failure BEFORE INSERT ON spot_grid_legs WHEN NEW.cell=4 BEGIN SELECT RAISE(ABORT,'fail'); END")
            c.commit()
        self.submit(q,want=500)
        self.assertEqual(self.wallet(self.a,'spot'),300)
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.1'))
        with closing(sqlite3.connect(self.f.db)) as c:
            self.assertEqual(c.execute('SELECT count(*) FROM orders WHERE uid=?',(self.uid,)).fetchone()[0],0)
            c.execute("DROP TRIGGER grid_failure")
            c.commit()
        i=self.submit(q)['id']
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=True,reason='保护测试')
        p=self.view(i)
        self.assertEqual((p['state'],p['open'],p['cancelled']),('protected',0,4))
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=False,reason='保护测试')
        self.quote()
        self.assertEqual(self.wallet(self.a,'spot',field='held'),0)
        self.audit(1,4)

    def test_quote_only_entry_then_self_trade_protection(self):
        i=self.submit(grids=2,lower='1800',upper='1900',rounds=2)['id']
        self.assertEqual(self.view(i)['heldBase'],'0')
        # Entire range below the reference. The strategy does not spend any base on startup.
        self.order(self.b,'sell','.01',1850)
        self.wait_count(i,3)
        self.order(self.b,'buy','.01',1900)
        self.wait_count(i,4)
        self.f.cmd(self.a,'cancel_order',id=self.view(i)['heads'][0]['order'])
        self.order(self.a,'sell','.01',1850,selfTradePreventionMode='EXPIRE_MAKER')
        self.wait_for(lambda:self.view(i)['state']=='stopped')
        self.assertEqual(self.view(i)['completed'],1)
        self.assertEqual(self.wallet(self.a,'spot'),D('300.5'))
        self.audit(1,4)
# Cross-module checks run on isolated HTTP services as well.

    def test_real_timer_expiration_when_owner_is_offline(self):
        i=self.submit(seconds=30)['id']
        self.order(self.b,'sell','.005',1900)
        self.f.stop()
        time.sleep(30.1)
        self.f.start()
        self.wait_for(lambda:self.view(i)['state']=='expired')
        p=self.view(i)
        self.assertEqual((p['orders'],p['cancelled'],p['heldQuote'],p['heldBase']),(4,4,'0','0'))
        self.assertEqual(self.wallet(self.a,'spot'),D('290.5'))
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.105'))
        self.audit(1,4)

    def test_exact_bnb_discount_does_not_subtract_native_or_quote_twice(self):
        self.move(self.a,'spot','.1','BNB')
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol='ETH',expected='0',makerPpm=500,takerPpm=1000)
        self.f.cmd(self.a,'set_bnb_fee',enabled=True,expected='0')
        i=self.submit()['id']
        self.order(self.b,'sell','.0101',1900)
        self.wait_count(i,5)
        self.order(self.b,'buy','.01',2000)
        p=self.wait_count(i,6)
        self.stop(i)
        d=self.detail(i)
        paid=sum(D(x['bnbFee']) for x in d['items'])
        self.assertGreater(paid,0)
        self.assertEqual(self.wallet(self.a,'spot','BNB'),D('.1')-paid)
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.1001'))
        self.assertEqual(self.wallet(self.a,'spot'),D('300.81'))
        self.assertEqual(p['totals']['net'],dict(base='0.0001',quote='0.81',bnbFee=str(paid)))
        self.assertEqual(p['totals']['net'],p['totals']['paired'])
        self.audit(1,6)

    def test_quota_atomic_then_reduced_limit_blocks_only_next_grid_submission(self):
        from test_order_limits import rules,counts
        rules(self.f,self.admin,counts(3))
        self.submit(want=422)
        self.assertEqual(self.wallet(self.a,'spot'),300)
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.1'))
        self.audit(0,0)
        rules(self.f,self.admin,counts(4))
        i=self.submit()['id']
        rules(self.f,self.admin,counts(2))
        self.order(self.b,'sell','.01',1900)
        self.wait_for(lambda:self.view(i)['state']=='failed')
        p=self.view(i)
        self.assertIn('名额',p['reason'])
        self.assertEqual((p['orders'],p['cancelled'],p['heldQuote'],p['heldBase']),(4,3,'0','0'))
        self.assertEqual(self.wallet(self.a,'spot'),281)
        self.assertEqual(self.wallet(self.a,'spot','ETH'),D('.11'))
        self.audit(1,4)

    def test_reject_modified_ladder_missing_leg_or_rewritten_confirmation_in_copy(self):
        from test_ledger_recovery import command
        i=self.submit()['id']
        self.order(self.b,'sell','.01',1900)
        self.wait_count(i,5)
        self.stop(i)
        self.audit(1,5)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            for sql in ["UPDATE spot_grid_legs SET leg=12 WHERE seq=1","DELETE FROM spot_grid_legs","UPDATE spot_grids SET quantity=2","DELETE FROM spot_grids"]:
                with self.assertRaises(sqlite3.IntegrityError):db.execute(sql)
        for n,sql in enumerate([
                "DELETE FROM spot_grid_legs WHERE leg=1 AND cell=2",
                "UPDATE spot_grids SET request=json_set(request,'$.terms.layout.cells[0].ask','1910')",
                "UPDATE spot_grids SET cancelled=27",
                "UPDATE spot_grid_legs SET cell=4 WHERE leg=2",
                "UPDATE commands SET fingerprint='modified' WHERE json_extract(result,'$.kind')='spot_grid'",
                "DROP TABLE spot_grid_hits"]):
            copy=self.f.path/f'grid-copy-{n}.sqlite3'
            with closing(sqlite3.connect(self.f.db)) as src,closing(sqlite3.connect(copy)) as dst,dst:
                src.backup(dst)
                for trigger in ['grid_leg_preserve','grid_leg_keep','grid_finish']:
                    dst.execute('DROP TRIGGER '+trigger)
                dst.execute(sql)
            command(self.f,'audit-wallets',db=copy,ok=False)
# A snapshot, a private feed delta and a reconnect must agree on the parent grid.

    def test_private_stream_initial_reverse_and_cancel_know_parent_cell(self):
        from test_account_stream import SNAPSHOT,PrivateSocket
        ca=self.f.api(SNAPSHOT,self.a)['accountStream']['cursor']
        with closing(PrivateSocket(self.f)) as channel:
            self.assertEqual(channel.subscribe(channel.proof(self.f,self.a),ca)['event'],'ready')
            i=self.submit()['id']
            first=channel.next('update')
            live=self.f.api(SNAPSHOT,self.a)['orders']
            self.assertEqual(len(first['orders']),4)
            self.assertEqual({r['grid_id'] for r in first['orders']},{i})
            for arr in [first['orders'],live]:
                self.assertEqual(sorted(r['grid_cell'] for r in arr),[1,2,3,4])
            self.order(self.b,'sell','.01',1900)
            child=self.wait_count(i,5)['heads'][1]['order']
            for _ in range(2):
                report=channel.next('update')
                if any(o['id']==child for o in report['orders']):break
            leg=next(o for o in report['orders'] if o['id']==child)
            self.assertEqual((leg['grid_id'],leg['grid_cell'],leg['side'],leg['price']),(i,2,'sell','2000'))
            self.assertFalse(any(o.get('grid_id') for o in self.me(self.b)['orders']))
        self.f.cmd(self.a,'cancel_order',id=child)
        with closing(PrivateSocket(self.f)) as after:
            delta=after.subscribe(after.proof(self.f,self.a),report['cursor'])
            row=next(o for o in delta['orders'] if o['id']==child)
            self.assertEqual((row['grid_id'],row['grid_cell'],row['state']),(i,2,'cancelled'))
        self.stop(i)
        self.audit(1,5)
