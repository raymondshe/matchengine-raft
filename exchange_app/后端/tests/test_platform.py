"""Exercise the public HTTP entry points with two local read-only chain fixtures."""
import sqlite3
import time
import unittest
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal

from fixture import Instance


class PlatformCase(unittest.TestCase):
    sandbox = False
    @classmethod
    def setUpClass(cls):
        cls.f = Instance(sandbox=cls.sandbox).__enter__()
        cls.addClassCleanup(cls.f.__exit__, None, None, None)
        cls.admin = cls.f.api('/login', data=cls.f.staff['平台管理员'])['token']
        cls.support = cls.f.api('/login', data=cls.f.staff['客服坐席'])['token']

    def user(self, label):
        email=label+'_'+uuid.uuid4().hex[:6]+'@customer.test'
        credentials = {'login':email,'email':email,'password':uuid.uuid4().hex,'nick':label}
        token = self.f.signup(credentials)['token']
        return token, self.me(token)['user']['id'], credentials

    def me(self, token):
        return self.f.api('/me', token)

    def wallet(self, token, wallet='funding', asset='USDT', field='free'):
        rows = self.me(token)['wallets']
        return next((Decimal(r[field]) for r in rows if r['wallet']==wallet and r['asset']==asset), Decimal(0))

    def credit(self, token, amount, *, net='ERC20', native=False):
        me = self.me(token)
        raw = me['user']['id'].replace('-','').ljust(40, '1')
        if not any(r['network']==net for r in me['addresses']):
            self.f.allocate(token, net, raw)
        tx = self.f.transfer_event(net, raw, amount, native=native)
        self.assertEqual(self.f.verify(token, net, tx)['new'], 1)
        return raw, tx

    def move(self, token, destination, amount, asset='USDT', source='funding', want=200):
        return self.f.cmd(token,'transfer',asset=asset,quantity=str(amount),want=want,**{'from':source,'to':destination})

    def order(self, token, side, q, price, *, sym='ETH', venue='spot', kind='limit', want=200, **more):
        return self.f.cmd(token, 'order', side=side, quantity=str(q), price=str(price), symbol=sym,
                          venue=venue, type=kind, want=want, **more)

    def wait_for(self, check, seconds=22):
        end = time.monotonic()+seconds
        while time.monotonic() < end:
            if check():
                return
            time.sleep(.25)
        self.fail('Timed out waiting for the service worker')

    def tearDown(self):
        with closing(sqlite3.connect(self.f.db)) as db, db:
            totals = dict(db.execute('SELECT asset,SUM(free+held) FROM wallets GROUP BY asset'))
            deposited = dict(db.execute('SELECT asset,SUM(amount) FROM deposits GROUP BY asset'))
            grants=db.execute('SELECT COUNT(*) FROM sandbox_grants').fetchone()[0]
            if self.sandbox:
                self.assertEqual(deposited,{})
                expected={'USDT':grants*1000*10**8} if grants else {}
                if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='sandbox_trade_grants'").fetchone():
                    n=db.execute('SELECT COUNT(*) FROM sandbox_trade_grants').fetchone()[0]
                    if n:expected.update(BTC=n*1000000,ETH=n*50000000,BNB=n*200000000,SOL=n*1000000000)
                cash=dict(db.execute('SELECT channel,SUM(cents) FROM sandbox_cash GROUP BY channel'))
                self.assertEqual(cash, {ch:grants*300000 for ch in ('alipay','wechat','bank')} if grants else {})
            else:
                self.assertEqual(grants,0)
                self.assertEqual(db.execute('SELECT COUNT(*) FROM sandbox_cash').fetchone()[0],0)
                expected=deposited.copy()
                for asset,paid in db.execute("SELECT asset,SUM(amount) FROM withdrawals WHERE state='done' GROUP BY asset"):
                    expected[asset]=expected.get(asset,0)-paid
                expected={asset:qty for asset,qty in expected.items() if qty}
            if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='xlan_settlements'").fetchone():
                issued, burned=db.execute("SELECT COALESCE(SUM(MAX(delta,0)),0),COALESCE(SUM(MAX(-delta,0)),0) FROM xlan_settlements").fetchone()
                self.assertLessEqual(burned, issued)
                self.assertLessEqual(issued, 100_000_000 * 10**8)
                self.assertNotIn('XLAN', deposited)
                if issued>burned:
                    expected['XLAN']=issued-burned
            self.assertEqual({k:v for k,v in totals.items() if v},expected)
            self.assertEqual(db.execute("SELECT COUNT(*) FROM wallets WHERE free<0 OR held<0").fetchone()[0],0)
            history = dict(db.execute('SELECT asset,SUM(free_delta+held_delta) FROM movements GROUP BY asset'))
            self.assertEqual({k:v for k,v in history.items() if v}, expected)


class ExchangeFlows(PlatformCase):
    def test_custody_movements_never_mint_deposits_and_solid_network_is_pinned(self):
        source,_,_=self.user('custody-origin')
        dest,_,_=self.user('custody-destination')
        origin,receive=uuid.uuid4().hex+'91'*4,uuid.uuid4().hex+'92'*4
        self.f.allocate(source,'ERC20',origin)
        for net in ('ERC20','TRC20'):
            self.f.allocate(dest,net,receive)
            h=self.f.transfer_event(net,receive,'2')
            logs=self.f.eth[h]['receipt']['logs'] if net=='ERC20' else self.f.tron[h]['log']
            prefix='0x' if net=='ERC20' else ''
            logs[0]['topics'][1]=prefix+'0'*24+origin
            self.f.verify(dest,net,h,want=422)
            local=self.f.transfer_event(net,receive,'3')
            external=self.f.eth[local]['receipt']['logs'][0] if net=='ERC20' else self.f.tron[local]['log'][0]
            external=dict(external,logIndex='0x4')
            logs.append(external)
            self.assertEqual(self.f.verify(dest,net,h)['new'],1)
            self.assertEqual(self.f.verify(dest,net,h)['new'],0)
        self.assertEqual(self.wallet(dest),6)
        h=self.f.transfer_event('ERC20',receive,1,native=True)
        self.f.eth[h]['transaction']['from']='0x'+origin
        self.f.verify(dest,'ERC20',h,want=422)
        good=self.f.tron_genesis
        self.f.tron_genesis='0'*55+'1'+good[-8:]
        try:
            h=self.f.transfer_event('TRC20',receive,'9')
            self.f.verify(dest,'TRC20',h,want=422)
        finally:self.f.tron_genesis=good
        self.assertEqual(self.wallet(dest),6)

    def test_01_dual_network_confirmation_and_replay(self):
        u, _, _ = self.user('chain')
        other, _, _ = self.user('other')
        for net in ('ERC20','TRC20'):
            with self.subTest(network=net):
                raw, tx = self.credit(u, 125, net=net)
                self.assertEqual(self.f.verify(u, net, tx)['new'],0)
                self.f.allocate(other, net, self.me(other)['user']['id'].replace('-','').ljust(40,'2'))
                self.f.verify(other, net, tx, 422)
                self.f.verify(u, net, self.f.transfer_event(net,raw,9,success=False),422)
                self.f.verify(u, net, self.f.transfer_event(net,raw,9,contract='2'*40),422)
                concurrent = self.f.transfer_event(net,raw,3)
                with ThreadPoolExecutor(max_workers=4) as pool:
                    self.assertEqual(sum(pool.map(lambda _: self.f.verify(u,net,concurrent)['new'],range(4))),1)
                chain_attr = 'eth_chain' if net=='ERC20' else 'tron_chain'
                correct = getattr(self.f,chain_attr)
                try:
                    setattr(self.f,chain_attr,'0x2')
                    self.f.verify(u,net,tx,422)
                finally:
                    setattr(self.f,chain_attr,correct)
        self.assertEqual(self.wallet(u),256)
        raw, _ = self.credit(u, '1.25', native=True)
        self.assertEqual(self.wallet(u, asset='ETH'),Decimal('1.25'))
        tx = self.f.transfer_event('ERC20',raw,10)
        tip = self.f.tip
        self.f.tip = tip-1
        self.f.verify(u,'ERC20',tx,422)
        self.f.tip = tip
        self.f.eth[tx]['receipt']['blockHash']='0x'+'f'*64
        self.f.verify(u,'ERC20',tx,422)
        self.f.eth[tx]['receipt']['blockHash']='0x'+format(tip,'064x')
        allocated=self.f.times[tip]
        self.f.times[tip]=allocated-3600
        self.f.verify(u,'ERC20',tx,422)
        self.f.times[tip]=allocated
        self.assertEqual(self.wallet(u),256)
        scanned = self.f.transfer_event('ERC20',raw,7,auto=True)
        self.f.stop()
        self.f.start()
        self.wait_for(lambda:self.wallet(u)==263)
        self.assertEqual(self.f.verify(u,'ERC20',scanned)['new'],0)
        self.assertEqual(self.wallet(other),0)

    def test_02_transfer_and_price_time_matching(self):
        a, _, _ = self.user('maker')
        b, _, _ = self.user('taker')
        c, _, _ = self.user('maker2')
        self.credit(a,1,native=True); self.credit(c,1,native=True); self.credit(b,3000)
        self.move(a,'spot',1,'ETH'); self.move(c,'spot',1,'ETH')
        nonce=uuid.uuid4().hex
        params={'from':'funding','to':'spot','asset':'USDT','quantity':'2500'}
        with ThreadPoolExecutor(max_workers=3) as pool:
            ids=list(pool.map(lambda _:self.f.cmd(b,'transfer',nonce=nonce,**params)['id'],range(3)))
        self.assertEqual(len(set(ids)),1); self.assertEqual(self.wallet(b,'spot'),2500)
        self.f.cmd(b,'transfer',nonce=nonce,want=422,**{**params,'quantity':'100'})
        self.move(b,'spot',600,want=422)
        first=self.order(a,'sell','.4',1950); second=self.order(c,'sell','.5',1950)
        take=self.order(b,'buy','.6',2000)
        self.assertEqual(take['filled'],'0.6')
        self.assertEqual(self.wallet(b,'spot'),1330); self.assertEqual(self.wallet(b,'spot','ETH'),Decimal('.6'))
        self.assertEqual(self.wallet(a,'spot'),780); self.assertEqual(self.wallet(c,'spot'),390)
        self.assertEqual(next(x['state'] for x in self.me(a)['orders'] if x['id']==first['id']),'filled')
        self.f.cmd(c,'cancel_order',id=second['id'])
        self.assertEqual(self.wallet(c,'spot','ETH'),Decimal('.8'))
        self.order(b,'buy','.1',2000,kind='market',want=422)
        self.assertEqual(self.wallet(b,'spot'),1330)
        self.assertEqual(self.f.api('/market?symbol=ETH')['book']['sell'],[])

    def test_03_c2c_escrow_dispute_and_expiry(self):
        a, aid, _ = self.user('merchant')
        b, _, _ = self.user('buyer')
        self.credit(a,450)
        self.f.cmd(a,'merchant_apply')
        self.f.cmd(self.admin,'merchant_review',target=aid,decision='approved',required='50',reason='联调商家')
        self.f.cmd(a,'merchant_pledge',quantity='50')
        fields=dict(side='sell',price='7.10',quantity='200',minimum='10',maximum='100',method='转账',payment='隔离环境收款说明')
        ad=self.f.cmd(a,'ad',**fields)['id']
        self.assertNotIn('payinfo',self.f.api('/ads')[0]); self.assertEqual(self.wallet(a,field='held'),200)
        self.f.cmd(a,'p2p_order',ad=ad,quantity='20',want=422)
        order=self.f.cmd(b,'p2p_order',ad=ad,quantity='100')
        self.assertEqual(order['fiat'],'710')
        self.f.cmd(b,'p2p_step',id=order['id'],step='release',want=422)
        self.f.cmd(b,'p2p_step',id=order['id'],step='paid')
        nonce=uuid.uuid4().hex
        authorization=self.f.release_proof(a,order['id'],nonce)
        for _ in range(2):
            self.f.cmd(a,'p2p_step',id=order['id'],step='release',nonce=nonce,verification=authorization)
        self.assertEqual(self.wallet(b),100)
        order=self.f.cmd(b,'p2p_order',ad=ad,quantity='40')['id']
        self.f.cmd(b,'p2p_step',id=order,step='dispute',reason='申请核查')
        self.assertIn(order,[t['linked'] for t in self.f.api('/tickets',b)])
        self.f.cmd(self.admin,'p2p_step',id=order,step='resolve_refund',reason='凭证已核对')
        self.assertEqual(self.wallet(a,field='held'),100)
        expired=self.f.cmd(b,'p2p_order',ad=ad,quantity='20')['id']
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute('UPDATE p2p_orders SET deadline=? WHERE id=?',(int(time.time())-10,expired))
        self.f.cmd(b,'p2p_step',id=expired,step='paid',want=422)
        self.wait_for(lambda:any(p['id']==expired and p['state']=='expired' for p in self.me(b)['p2p']))
        self.f.cmd(a,'unlist',id=ad)
        self.assertEqual(self.wallet(a),300); self.assertEqual(self.wallet(a,field='held'),0)
        buying=self.f.cmd(a,'ad',**{**fields,'side':'buy'})['id']
        order=self.f.cmd(b,'p2p_order',ad=buying,quantity='30',payment='测试账户说明')['id']
        self.assertEqual(self.wallet(b,field='held'),30)
        self.f.cmd(a,'p2p_step',id=order,step='paid')
        self.f.release(b,order)
        self.assertEqual(self.wallet(b),70); self.assertEqual(self.wallet(a),330)
        self.f.cmd(a,'unlist',id=buying)

    def test_04_bilateral_contracts_and_risk(self):
        a, _, _ = self.user('long'); b, _, _ = self.user('short')
        for u in (a,b):
            self.credit(u,2000)
            self.move(u,'futures',2000)
        fields=dict(venue='perp',sym='BTC',leverage=10)
        self.order(a,'buy','.05',60000,**fields)
        self.order(b,'sell','.05',60000,**fields)
        lot=self.me(a)['contracts'][0]['id']
        self.assertEqual(self.wallet(a,'futures',field='held'),300)
        self.order(a,'sell','.06',60500,intent='close',contract=lot,want=422,**fields)
        self.order(a,'sell','.02',60500,intent='close',contract=lot,**fields)
        self.order(b,'buy','.02',60500,intent='close',contract=lot,**fields)
        self.assertEqual(self.wallet(a,'futures'),1830)
        self.assertEqual(self.wallet(b,'futures'),1810)
        self.assertEqual(next(l['quantity'] for l in self.me(a)['contracts'] if l['state']=='open'),'0.03')
        self.f.prices['BTC']=53000
        try:
            self.wait_for(lambda:any(l['state']=='liquidated' for l in self.me(a)['contracts']),30)
            self.assertEqual(self.wallet(a,'futures',field='held'),0)
            self.assertEqual(self.wallet(a,'futures')+self.wallet(b,'futures'),4000)
        finally:
            self.f.prices['BTC']=60000

    def test_05_margin_lending_and_settlement(self):
        a, _, _ = self.user('borrower'); b, _, _ = self.user('sellerm')
        self.credit(self.admin,1000); self.credit(a,400); self.credit(b,1,native=True)
        self.f.cmd(self.admin,'fund_pool',quantity='500')
        self.move(a,'margin:ETH',300); self.move(b,'spot',1,'ETH')
        self.f.cmd(a,'borrow',symbol='ETH',quantity='800',want=422)
        self.f.cmd(a,'borrow',symbol='ETH',quantity='400')
        self.assertGreaterEqual(Decimal(self.me(a)['debt']),400)
        self.move(a,'funding',600,source='margin:ETH',want=422)
        self.order(b,'sell','.10',2000)
        self.order(a,'buy','.10',2000,wallet='margin')
        self.assertEqual(self.wallet(a,'margin:ETH','ETH'),Decimal('.1'))
        paid=self.f.cmd(a,'repay',symbol='ETH',quantity='500')
        self.assertGreaterEqual(Decimal(paid['amount']),400)
        self.assertEqual(self.me(a)['debt'],'0')
        self.assertGreaterEqual(Decimal(self.me(a)['pool']),500)

    def test_06_chat_permissions_and_account_controls(self):
        a, aid, creds=self.user('chat')
        b, _, _=self.user('visitor')
        self.credit(a,30); self.move(a,'spot',20)
        oid=self.order(a,'buy','.01',1000)['id']
        self.f.api('/staff/users',b,want=403); self.f.api('/staff/overview',self.support,want=403)
        self.f.cmd(self.support,'user_control',target=aid,field='frozen',value=True,reason='权限检查',want=403)
        self.f.cmd(self.admin,'user_control',target=aid,field='frozen',value=True,reason='账户核查')
        self.assertEqual(next(r['state'] for r in self.me(a)['orders'] if r['id']==oid),'cancelled')
        self.move(a,'spot',1,want=403)
        tid=self.f.cmd(a,'ticket',subject='账户咨询',body='请协助核查')['id']
        self.f.api('/tickets/'+tid+'/messages',b,want=422)
        self.f.cmd(self.support,'message',id=tid,body='还没接入',want=422)
        self.f.cmd(self.support,'claim_ticket',id=tid)
        seq=self.f.cmd(self.support,'message',id=tid,body='客服已接入')['seq']
        self.assertEqual(next(t['unread'] for t in self.f.api('/tickets',a) if t['id']==tid),1)
        self.f.cmd(a,'chat_read',id=tid,seq=seq)
        self.assertEqual(next(t['unread'] for t in self.f.api('/tickets',a) if t['id']==tid),0)
        self.assertEqual(self.f.api('/tickets/'+tid+'/messages?after='+str(seq-1),a)['messages'][0]['body'],'客服已接入')
        self.f.cmd(self.support,'end_ticket',id=tid)
        self.f.cmd(a,'message',id=tid,body='关闭后回复',want=422)
        outgoing=self.f.cmd(self.admin,'staff_contact',target=aid,subject='处理结果',body='账户核查完成')['id']
        self.assertEqual(next(r['unread'] for r in self.f.api('/tickets',a) if r['id']==outgoing),1)
        self.f.cmd(self.admin,'user_control',target=aid,field='frozen',value=False,reason='已核实')
        self.move(a,'spot',1)
        self.f.cmd(self.admin,'user_control',target=aid,field='banned',value=True,reason='登录核查')
        self.f.api('/me',a,want=401)
        self.f.api('/login',data=creds,want=403)
        self.f.cmd(self.admin,'user_control',target=aid,field='banned',value=False,reason='登录核查完成')
        new=self.f.api('/login',data=creds)['token']
        self.assertNotEqual(a,new)
        self.assertEqual(self.me(new)['user']['id'],aid)
        self.assertGreaterEqual(len([r for r in self.f.api('/staff/audit',self.admin) if r['target']==aid]),5)
        self.assertIn('totals',self.f.api('/staff/overview',self.admin))

    def test_07_solidified_tron_scan_resumes(self):
        u, _, _ = self.user('scantron')
        raw = self.me(u)['user']['id'].replace('-', '').ljust(40, '3')
        self.f.allocate(u, 'TRC20', raw)
        tx = self.f.transfer_event('TRC20', raw, '13.03', auto=True)
        # Advance only the fixture's chain history into the worker's mature scan window.
        before = int(time.time()) - 360
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute('UPDATE addresses SET assigned=? WHERE network=? AND uid=?',
                       (before, 'TRC20', self.me(u)['user']['id']))
        self.f.tron[tx]['blockTimeStamp'] = (before + 60) * 1000
        self.f.tron_blocks[self.f.tron[tx]['blockNumber']]['block_header']['raw_data']['timestamp'] = (before + 60) * 1000
        self.f.stop()
        self.f.start()
        self.wait_for(lambda: self.wallet(u) == Decimal('13.03'))
        self.assertEqual(self.f.verify(u, 'TRC20', tx)['new'], 0)
        self.f.stop()
        self.f.start()
        self.assertEqual(len(self.me(u)['deposits']), 1)

    def test_08_margin_liquidation_requires_a_bid(self):
        a, _, _ = self.user('riskmargin')
        b, _, _ = self.user('bidder')
        self.credit(a, 1, native=True)
        self.credit(b, 2500)
        self.credit(self.admin, 1000)
        self.move(a, 'margin:ETH', 1, 'ETH')
        self.move(b, 'spot', 2000)
        self.f.cmd(self.admin, 'fund_pool', quantity='1000')
        self.f.cmd(a, 'borrow', symbol='ETH', quantity='1000')
        # At the original mark, the remaining ETH alone covers the USD debt.
        self.move(a, 'funding', 1000, source='margin:ETH')
        self.f.prices['ETH'] = 1050
        try:
            self.wait_for(lambda: self.f.api('/market?symbol=ETH')['mark']['price'] == '1050')
            self.order(b, 'buy', '1', 1050)
            self.wait_for(lambda: self.me(a)['debt'] == '0', 25)
            self.assertEqual(self.wallet(b, 'spot', 'ETH'), 1)
            self.assertGreater(self.wallet(a, 'margin:ETH'), 49)
        finally:
            self.f.prices['ETH'] = 2000

    def test_09_contract_price_improvement_and_position_pnl(self):
        long, _, _ = self.user('pricebuy')
        short, _, _ = self.user('pricesell')
        for u in (long, short):
            self.credit(u, 1000)
            self.move(u, 'futures', 1000)
        fields = dict(venue='perp', sym='SOL', leverage=5)
        self.order(short, 'sell', '10', 98, **fields)
        result = self.order(long, 'buy', '10', 101, **fields)
        self.assertEqual(result['filled'], '10')
        lot = self.me(long)['contracts'][0]
        self.assertEqual(lot['entry'], '98')
        self.assertEqual(lot['long_margin'], '196')
        self.assertEqual(lot['short_margin'], '196')
        self.assertEqual(lot['unrealized'], '20')
        self.assertEqual(self.me(short)['contracts'][0]['unrealized'], '-20')
        self.assertEqual(self.wallet(long, 'futures', field='held'), 196)

    def test_10_chart_history_sources_and_boundaries(self):
        public='/klines?symbol=ETHUSDT&interval=1m&source=spot&limit=2&endTime=1706745720000'
        rows=self.f.api(public)
        self.assertEqual([r[0] for r in rows], [1706745660000,1706745720000])
        self.assertTrue(all(len(r)==6 for r in rows))
        count=len(self.f.chart_requests)
        self.assertEqual(self.f.api(public),rows)
        self.assertEqual(len(self.f.chart_requests),count)
        self.f.api(public.replace('source=spot','source=mark'))
        self.assertTrue(self.f.chart_requests[-1][0].endswith('markPriceKlines'))
        self.f.api(public.replace('1m','invalid'),want=422)
        self.f.api(public.replace('limit=2','limit=501'),want=422)
        self.f.api(public+'&startTime=1800000000000',want=422)
        a,_,_=self.user('chartsell'); b,_,_=self.user('chartbuy')
        self.credit(a,1,native=True);self.credit(b,1000)
        self.move(a,'spot',1,'ETH');self.move(b,'spot',1000)
        feb=1706745600
        for price,stamp in [(1990,feb-5),(2000,feb+3),(2010,feb+3)]:
            self.order(a,'sell','0.02',price)
            fill=self.order(b,'buy','0.02',price)
            with closing(sqlite3.connect(self.f.db)) as db, db:
                db.execute('UPDATE fills SET created=? WHERE buy=?',(stamp,fill['id']))
        base='/klines?source=venue-spot&symbol=ETHUSDT&'
        monthly=self.f.api(base+'interval=1M&startTime=1704067200000&endTime=1709251199999')
        self.assertEqual(monthly,[[1704067200000,'1990','1990','1990','1990','0.02'],[feb*1000,'2000','2010','2000','2010','0.04']])
        self.assertEqual(self.f.api(base+'interval=1m&endTime='+str(feb*1000-1)+'&limit=1')[0][4],'1990')
        self.assertEqual(self.f.api(base+'interval=1w&startTime=1706486400000&endTime=1707091199999')[0], [1706486400000,'1990','2010','1990','2010','0.06'])
        self.assertEqual(self.f.api(base.replace('venue-spot','venue-perp')+'interval=1M&endTime=1709251199999'),[])
        self.assertEqual(self.f.api(base+'interval=1M&endTime=1709251199999&limit=1'),monthly[-1:])
        self.assertEqual(self.f.api(base+'interval=1M&startTime=1704067200001&limit=1'),monthly[-1:])
        self.assertEqual(self.f.api(base+'interval=1s&startTime='+str((feb+3)*1000+1)+'&endTime='+str((feb+5)*1000)),[])
        # An active period can trade more than 64 bits of ledger units in total.
        with closing(sqlite3.connect(self.f.db)) as db, db:
            source=db.execute('SELECT buy,sell FROM fills WHERE created=? ORDER BY seq LIMIT 1',(feb+3,)).fetchone()
            db.executemany("INSERT INTO fills(buy,sell,venue,symbol,price,quantity,created) VALUES(?,?,'spot','ETH',?,?,?)",
                           [(*source,2000*10**8,10**17,feb+66)]*100)
        self.assertEqual(self.f.api(base+'interval=1s&endTime='+str((feb+66)*1000)+'&limit=1'),
                         [[(feb+66)*1000,'2000','2000','2000','2000','100000000000']])

if __name__=='__main__':
    unittest.main(verbosity=2)
