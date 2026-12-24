"""Authenticated native funding, custody provenance and four independent spot order books."""
import base64
import concurrent.futures
import threading
import json
import subprocess
import sqlite3
from contextlib import closing
from decimal import Decimal
import time
from urllib.parse import urlencode
from fixture import Instance, BIN
from native_fixture import NativeFixture,addr,SYSTEM
from test_platform import PlatformCase

class NativeMarkets(PlatformCase):
    @classmethod
    def setUpClass(cls):pass
    def setUp(self):
        self.f=Instance().__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.node=NativeFixture(self.f);self.addCleanup(self.node.close)
        self.admin=self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        self.support=self.f.api('/login',data=self.f.staff['客服坐席'])['token']
        self.user1,self.uid,self.creds=self.user('native-owner')
        self.user2,self.uid2,_=self.user('native-counter')
    def allocate(self,n,token=None,label=None):
        return self.node.assign(self,token or self.user1,n,label or self.uid)
    def history(self,n,token=None,**q):
        return self.f.api('/deposits/native?'+urlencode(dict(network=n,**q)),token or self.user1)
    def deposit(self,n,a,raw,t=None,**kwargs):
        r=self.node.create(n,a,raw,auto=False,**kwargs)
        if n=='BTC':self.node.heights[n]+=5
        return self.f.verify(t or self.user1,n,r)
    def tearDown(self):
        with closing(sqlite3.connect(self.f.db)) as d:
            self.assertEqual(d.execute('PRAGMA foreign_key_check').fetchall(),[])
            self.assertEqual(d.execute("""SELECT 1 FROM native_deposit_receipts n LEFT JOIN deposits d USING(network,txid,idx)
                WHERE n.amount>0 AND (d.amount IS NULL OR d.amount<>n.amount OR d.uid<>n.uid)
                   OR n.amount=0 AND d.txid IS NOT NULL""").fetchall(),[])
        super().tearDown()

    def test_bitcoin_outputs_confirmations_authenticated_device_and_raw_txid(self):
        n='BTC';a=self.allocate(n);other=self.allocate(n,self.user2,self.uid2)
        tx=self.node.create(n,a,3,extra=[(a,2),(other,7)],auto=False)
        self.f.verify(self.user1,n,tx,422)
        self.node.heights[n]+=5
        with concurrent.futures.ThreadPoolExecutor(6) as pool:
            receipts=list(pool.map(lambda _:self.f.verify(self.user1,n,tx),range(6)))
        self.assertEqual(sum(r['new'] for r in receipts),2)
        self.assertEqual(self.wallet(self.user1,'funding',n),Decimal('.00000005'))
        self.assertEqual(self.f.verify(self.user2,n,tx)['amount'],'0.00000007')
        self.assertEqual({r['index'] for r in self.history(n)['items']},{0,1})
        first=self.history(n,limit=1);second=self.history(n,limit=1,before=first['next'])
        self.assertNotEqual(first['items'][0]['seq'],second['items'][0]['seq'])
        self.assertEqual(len(self.history(n,self.user2)['items']),1)
        self.f.api('/deposits/native?network=BTC',self.user1,device='a'*64,want=401)
        self.f.api('/deposits/native?network=BTC&uid='+self.uid2,self.user1,want=422)
        bad=self.node.create(n,a,21,auto=False);self.node.heights[n]+=5
        self.node.records[n][bad]['row']['hex']=self.node.records[n][tx]['row']['hex']
        self.f.verify(self.user1,n,bad,422)
        external=self.node.address(n,'prevout-external')
        prev=self.node.create(n,external,400,auto=False)
        child=self.node.create(n,a,123,source=external,prev=prev,auto=False);self.node.heights[n]+=5
        self.node.records[n][child]['row']['vin'][0].pop('prevout')
        self.assertEqual(self.f.verify(self.user1,n,child)['amount'],'0.00000123')
        self.node.wrong.add(n);self.f.verify(self.user1,n,tx,503)
        self.node.wrong.remove(n)
        self.f.stop();self.f.start()
        self.assertEqual(self.f.verify(self.user1,n,tx)['recorded'],0)

    def test_allocation_anchor_custody_sources_and_network_validation(self):
        for n in ['BTC','BSC','SOL']:
            with self.subTest(n=n):
                a=self.node.address(n,self.uid)
                self.f.cli('add-address',n,a)
                old=self.node.create(n,a,10**10,auto=False)
                self.node.wrong.add(n);self.f.cmd(self.user1,'address',network=n,want=503)
                self.node.wrong.remove(n);self.f.cmd(self.user1,'address',network=n)
                other=self.allocate(n,self.user2,self.uid2)
                if n=='BTC':self.node.heights[n]+=5
                self.f.verify(self.user1,n,old,422)
                own=self.node.create(n,a,10**10,source=other,auto=False)
                if n=='BTC':self.node.heights[n]+=5
                self.f.verify(self.user1,n,own,422)
                self.f.verify(self.user2,n,own,422)
                self.assertEqual(self.history(n)['items'],[])
                self.f.verify(self.user1,n,'wrong',422)
        self.assertTrue(all(self.me(self.user1)['networks'][n] for n in ('BTC','BSC','SOL')))
        self.f.api('/staff/overview',self.support,want=403)

    def test_bsc_finality_reverts_same_block_retries_and_dust_carry(self):
        n='BSC';a=self.allocate(n);other=self.allocate(n,self.user2,self.uid2)
        tx=self.node.create(n,a,9_999_999_999,auto=False)
        self.node.final_bsc-=1;self.f.verify(self.user1,n,tx,422);self.node.final_bsc+=1
        result=self.f.verify(self.user1,n,tx)
        self.assertEqual((result['new'],result['recorded'],result['remainder']),(0,1,'0.000000009999999999'))
        self.assertEqual(self.f.verify(self.user1,n,tx)['recorded'],0)
        self.deposit(n,other,1,self.user2)
        self.assertEqual(self.wallet(self.user2,'funding','BNB'),0)
        self.assertEqual(self.deposit(n,a,1)['amount'],'0.00000001')
        self.assertEqual(self.history(n)['items'][0]['remainder'],'0')
        failed=self.node.create(n,a,10**18,valid=False,auto=True)
        self.f.verify(self.user1,n,failed,422)
        good=self.node.create(n,a,10**18+2,auto=True)
        self.wait_for(lambda:self.wallet(self.user1,'funding','BNB')==Decimal('1.00000001'))
        self.assertEqual(self.f.verify(self.user1,n,good)['recorded'],0)

    def test_solana_inner_transfers_actual_balance_dust_and_receipt_validation(self):
        n='SOL';a=self.allocate(n)
        tx=self.node.create(n,a,15,inner=True,auto=False)
        # The instruction requests 15 lamports but only 12 increased this account's balance.
        self.node.records[n][tx]['row']['meta']['postBalances'][1]=212
        r=self.f.verify(self.user1,n,tx)
        self.assertEqual((r['amount'],r['remainder']),('0.00000001','0.000000002'))
        self.assertEqual(self.history(n)['items'][0]['native'],'0.000000012')
        self.assertEqual(self.deposit(n,a,8)['remainder'],'0')
        for change in ('program','failed','signature','balances'):
            bad=self.node.create(n,a,10**9,auto=False)
            row=self.node.records[n][bad]['row']
            if change=='program':row['transaction']['message']['instructions'][0]['programId']=addr(n,'token-program')
            if change=='failed':row['meta']['err']={'err':'failed'}
            if change=='signature':row['transaction']['signatures'][0]=tx
            if change=='balances':row['meta']['postBalances']=[200]
            self.f.verify(self.user1,n,bad,422)
        self.assertEqual(self.wallet(self.user1,'funding',n),Decimal('.00000002'))
        custodian=self.allocate(n,self.user2,self.uid2)
        mixed=self.node.create(n,a,100,auto=False)
        row=self.node.records[n][mixed]['row'];row['meta']['postBalances'][1]+=50
        row['transaction']['message']['instructions'].append({'programId':SYSTEM,'parsed':{'type':'transfer',
            'info':{'source':custodian,'destination':a,'lamports':50}}})
        self.assertEqual(self.f.verify(self.user1,n,mixed)['amount'],'0.0000001')

    def test_slow_node_cannot_lock_trading_or_credit_a_revoked_session(self):
        self.credit(self.user2,200);self.move(self.user2,'spot',200)
        n='BTC';a=self.node.address(n,self.uid);self.f.cli('add-address',n,a)
        entered,release=threading.Event(),threading.Event()
        self.node.gate=(n,'getblockcount',entered,release)
        with concurrent.futures.ThreadPoolExecutor(3) as ex:
            pending=ex.submit(self.f.cmd,self.user1,'address',network=n)
            try:
                self.assertTrue(entered.wait(4))
                oid=ex.submit(self.order,self.user2,'buy','.01',2000).result(timeout=3)['id']
                self.assertFalse(pending.done())
            finally:release.set()
            self.assertEqual(pending.result()['address'],a)
        tx=self.node.create(n,a,500,auto=False);self.node.heights[n]+=5
        entered,release=threading.Event(),threading.Event()
        self.node.gate=(n,'getrawtransaction',entered,release)
        with concurrent.futures.ThreadPoolExecutor(2) as ex:
            pending=ex.submit(self.f.verify,self.user1,n,tx,401)
            try:
                self.assertTrue(entered.wait(4))
                self.f.api('/logout',self.user1,data={})
                self.f.cmd(self.user2,'cancel_order',id=oid)
            finally:release.set()
            pending.result()
        self.node.gate=None
        self.user1=self.f.api('/login',data=self.creds)['token']
        self.assertEqual(self.history(n)['items'],[])
        self.assertEqual(self.f.verify(self.user1,n,tx)['amount'],'0.000005')

    def test_operator_chain_proof_does_not_open_a_ledger(self):
        n='BTC';a=self.node.address(n,'public-reference')
        tx=self.node.create(n,a,123456789,auto=False);self.node.heights[n]+=5
        unused=self.f.path/'never-created.sqlite3'
        raw=subprocess.check_output([BIN,'verify-native-proof',n,a,tx],env={**self.f.env,'EXCHANGE_DB':str(unused)},text=True)
        proof=json.loads(raw)
        self.assertEqual((proof['network'],proof['outputs']),('BTC',[{'index':0,'native':'1.23456789'}]))
        self.assertFalse(unused.exists())
        self.assertEqual(self.history(n)['items'],[])

    def test_bitcoin_node_cookie_rotation(self):
        n='BTC';cookie=self.f.path/'node-cookie'
        cookie.write_text('local:one');cookie.chmod(0o600)
        self.f.stop();self.f.env['BTC_RPC_COOKIE_FILE']=str(cookie);self.f.start()
        def expect(value):self.node.auth='Basic '+base64.b64encode(value.encode()).decode()
        expect('local:one');a=self.allocate(n)
        tx=self.node.create(n,a,33,auto=False);self.node.heights[n]+=5
        expect('local:two');self.f.verify(self.user1,n,tx,503)
        cookie.write_text('local:two')
        self.assertEqual(self.f.verify(self.user1,n,tx)['amount'],'0.00000033')

    def test_indexed_markets_transfer_fill_conditional_order_chart_and_scope(self):
        spec={'BTC':('.005',60000,'.001'),'BSC':('2',400,'.1'),'SOL':('3',100,'.1')}
        self.credit(self.user2,5000);self.move(self.user2,'spot',5000)
        for n,(fund,price,q) in spec.items():
            asset='BNB' if n=='BSC' else n
            a=self.allocate(n);units={'BTC':8,'BSC':18,'SOL':9}[n]
            self.deposit(n,a,int(Decimal(fund)*10**units));self.move(self.user1,'spot',fund,asset)
            if asset == 'BNB':
                self.move(self.user1,'futures',q,asset,source='spot')
                self.assertEqual(self.wallet(self.user1,'futures',asset),Decimal(q))
                self.move(self.user1,'spot',q,asset,source='futures')
            else:
                self.move(self.user1,'futures',q,asset,source='spot',want=422)
            self.move(self.user1,'margin:ETH',q,asset,source='spot',want=422)
            self.order(self.user1,'sell',q,price,sym=asset,wallet='margin',want=422)
            self.order(self.user1,'sell',q,price,sym=asset)
            book=self.f.api('/market?symbol='+asset)
            self.assertIn(asset,book['symbols']);self.assertEqual(book['book']['sell'][0]['quantity'],q.replace('.','0.',1))
            self.assertEqual(self.order(self.user2,'buy',q,price,sym=asset)['state'],'filled')
            self.assertEqual(self.wallet(self.user2,'spot',asset),Decimal(q))
            plan=self.f.cmd(self.user1,'spot_condition',symbol=asset,wallet='spot',side='sell',quantity=q,
                            stopLoss=dict(execution='market',trigger=str(price-1),price=str(price-5)))
            self.assertEqual(self.f.api('/spot/conditions?wallet=spot&symbol='+asset,self.user1)['items'][0]['id'],plan['id'])
            self.assertFalse(any(row['id']==plan['id'] for row in self.f.api('/spot/conditions?wallet=spot&symbol=ETH',self.user1)['items']))
            path='/klines?'+urlencode(dict(source='venue-spot',symbol=asset+'USDT',interval='1m',limit=2))
            bars=self.f.api(path);self.assertTrue(bars);self.assertEqual(Decimal(str(bars[-1][4])),price)
            # A trade in an unrelated market cannot trigger this sell stop.
            self.assertEqual(self.f.api('/spot/conditions?id='+plan['id'],self.user1)['items'][0]['state'],'armed')
            self.order(self.user2,'buy',q,price-3,sym=asset)
            self.order(self.user1,'sell',q,price-2,sym=asset)
            self.order(self.user2,'buy',q,price-2,sym=asset)
            row=self.f.api('/spot/conditions?id='+plan['id'],self.user1)['items'][0]
            self.assertEqual(row['state'],'filled')
            self.assertEqual(self.wallet(self.user2,'spot',asset),Decimal(q)*3)

    def test_oco_reduction_enforces_native_lots_and_releases_only_the_original_asset(self):
        self.credit(self.user2,1000)
        self.move(self.user2,'spot',1000)
        pairs=[('BTC','BTC',8,'.02',60000,'.001','.00049','.000491'),
               ('BSC','BNB',18,'1',400,'.1','.051','.0511'),
               ('SOL','SOL',9,'2',100,'.2','.119','.1191')]
        for network,asset,decimals,funds,price,quantity,left,invalid in pairs:
            with self.subTest(symbol=asset):
                addr=self.allocate(network)
                self.deposit(network,addr,int(Decimal(funds)*10**decimals))
                self.move(self.user1,'spot',funds,asset)
                self.order(self.user1,'sell',quantity,price,sym=asset)
                self.order(self.user2,'buy',quantity,price,sym=asset)
                plan=self.f.cmd(self.user1,'spot_condition',symbol=asset,wallet='spot',side='sell',quantity=quantity,
                    takeProfit=dict(execution='maker',price=str(price+3)),
                    stopLoss=dict(execution='limit',trigger=str(price-2),price=str(price-3)))
                terms=self.f.api('/spot/conditions?id='+plan['id'],self.user1)['items'][0]['reductionTerms']
                body=dict(id=plan['id'],expected=terms)
                self.f.cmd(self.user1,'reduce_spot_condition',remaining=invalid,**body,want=422)
                reduced=self.f.cmd(self.user1,'reduce_spot_condition',remaining=left,**body)
                self.assertEqual((reduced['symbol'],reduced['asset'],reduced['marketPrice']),(asset,asset,str(price)))
                self.assertEqual(Decimal(reduced['released']),Decimal(quantity)-Decimal(left))
                self.assertEqual(self.wallet(self.user1,'spot',asset,'held'),Decimal(left))
                self.order(self.user2,'buy',left,price+3,sym=asset)
                self.assertEqual(self.wallet(self.user1,'spot',asset,'held'),0)
                self.assertEqual(self.wallet(self.user2,'spot',asset),Decimal(quantity)+Decimal(left))
        report=self.f.api('/spot/reductions/audit',self.admin)
        self.assertEqual((report['reductions'],report['mismatches']),(len(pairs),0))

    def test_recovering_disabled_owner_preserves_a_live_deposit_reorg_freeze(self):
        from run_account_protection import advance_fixture_clock
        import secrets
        network='BTC'
        address=self.allocate(network)
        self.deposit(network,address,100_000)
        height=self.history(network)['items'][0]['height']
        with self.node.lock:self.node.forks[network,height]='other'
        self.wait_for(lambda:self.me(self.user1)['user']['frozen'])
        device=secrets.token_hex(32)
        form=dict(email=self.creds['email'],purpose='disable',**self.f.email_proof('disable',self.creds,device))
        self.f.api('/auth/protection',data=form,device=device)
        advance_fixture_clock(self.f,self.uid)
        password=secrets.token_hex(24)
        restore=dict(email=self.creds['email'],purpose='restore',password=password,**self.f.email_proof('restore',self.creds,device))
        self.f.api('/auth/protection',data=restore,device=device)
        token=self.f.api('/login',data={**self.creds,'password':password},device=device)['token']
        status=lambda:self.f.api('/me',token,device=device)
        self.assertTrue(status()['user']['frozen'])
        self.assertEqual(status()['networkHolds'].get(network),height)
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=False,reason='核对独立链上保护',want=422)
        with self.node.lock:self.node.forks.pop((network,height))
        self.wait_for(lambda:not status()['user']['frozen'])
        self.assertGreater(self.f.api('/auth/security',token,device=device)['restorationHoldUntil'],0)
        self.f.cli('audit-account-protection')

    def test_reorg_protects_sale_proceeds_and_does_not_lift_manual_freezes(self):
        n='BTC';a=self.allocate(n);self.deposit(n,a,100_000)
        older=self.history(n)['items'][0]['height']
        self.move(self.user1,'spot','.0005','BTC')
        self.credit(self.user2,200);self.move(self.user2,'spot',200)
        self.order(self.user2,'buy','.0001',60000,sym='BTC')
        self.order(self.user1,'sell','.0001',60000,sym='BTC')
        self.assertEqual(self.wallet(self.user1,'spot','USDT'),6)
        resting=self.order(self.user1,'sell','.0001',60000,sym='BTC')['id']
        t3,uid3,_=self.user('later-credit')
        newer=self.allocate(n,t3,uid3);self.deposit(n,newer,200_000,t3)
        later=self.history(n,t3)['items'][0]['height']
        with self.node.lock:
            self.node.forks[n,older]='other';self.node.forks[n,later]='other'
        self.wait_for(lambda:self.me(self.user1)['networkHolds'].get(n)==older)
        self.assertTrue(self.me(self.user1)['user']['frozen'])
        self.assertTrue(self.me(t3)['user']['frozen'])
        self.assertFalse(self.me(self.user2)['user']['frozen'])
        self.assertEqual(self.me(self.user1)['depositRestrictions'],[{'network':'BTC','height':older}])
        self.order(self.user2,'buy','.0001',60000,sym='BTC',want=503)
        self.move(self.user1,'funding',1,'USDT',source='spot',want=403)
        self.wait_for(lambda:next(r for r in self.me(self.user1)['orders'] if r['id']==resting)['state']=='cancelled')
        self.order(self.user2,'buy','.01',2000,sym='ETH')
        admin=next(x for x in self.f.api('/staff/overview',self.admin)['nativeNetworks'] if x['network']==n)
        self.assertEqual((admin['conflictHeight'],admin['affected']),(older,2))
        self.f.cmd(self.admin,'user_control',target=uid3,field='frozen',value=False,reason='仍在区块复核',want=422)
        self.f.cmd(self.admin,'user_control',target=uid3,field='frozen',value=True,reason='独立人工冻结')
        self.f.stop();self.f.start()
        self.assertTrue(self.me(self.user1)['user']['frozen'])
        with self.node.lock:
            self.node.forks.pop((n,older));self.node.forks.pop((n,later))
        self.wait_for(lambda:n not in self.me(self.user1)['networkHolds'])
        self.assertFalse(self.me(self.user1)['user']['frozen'])
        self.assertTrue(self.me(t3)['user']['frozen'])
        self.move(self.user1,'funding',1,'USDT',source='spot')
        self.f.cmd(self.admin,'user_control',target=uid3,field='frozen',value=False,reason='人工复核结束')
        self.assertEqual(len(self.history(n)['items']),1)

    def test_spot_lot_filters_apply_to_orders_conditions_and_amendments(self):
        self.credit(self.user1,1000);self.move(self.user1,'spot',1000)
        for coin,n,price,step,bad_qty,good_qty in [('BTC','BTC',60000,'.00001','.000101','.00011'),('BNB','BSC',400,'.001','.0201','.021'),('SOL','SOL',100,'.001','.1001','.101')]:
            rules=self.f.api('/market?symbol='+coin)['rules']
            self.assertEqual((Decimal(rules['quantityStep']),rules['minNotional'],rules['priceTick']),(Decimal(step),'5','0.01'))
            self.order(self.user1,'buy',bad_qty,price,sym=coin,want=422)
            oid=self.order(self.user1,'buy',good_qty,price,sym=coin)['id']
            snap=next(r for r in self.me(self.user1)['orders'] if r['id']==oid)
            expected={'revision':snap['edit_revision'],'remaining':snap['remaining'],'quantity':snap['quantity'],'price':snap['price']}
            self.f.cmd(self.user1,'amend_order',id=oid,wallet='spot',venue='spot',symbol=coin,remaining=bad_qty,price=str(price),expected=expected,want=422)
            error=self.f.cmd(self.user1,'spot_condition',symbol=coin,wallet='spot',side='buy',quantity=bad_qty,
                    stopLoss=dict(execution='market',trigger=str(price+1),price=str(price+3)),want=422)
            self.assertIn('数量',error['error'])
            self.f.cmd(self.user1,'cancel_order',id=oid)
    def test_automatic_scan_coinbase_maturity_multi_output_and_solana_pagination(self):
        n='BTC';a=self.allocate(n);b=self.allocate(n,self.user2,self.uid2)
        transfer=self.node.create(n,a,120,extra=[(b,30)])
        height=self.node.records[n][transfer]['height']
        miner=self.node.create(n,a,200,coinbase=True);self.node.heights[n]+=5
        def processed_block():
            with closing(sqlite3.connect(self.f.db)) as db:
                row=db.execute('SELECT height FROM native_block_cursor WHERE network=?',(n,)).fetchone()
                return row is not None and row[0]>=height
        self.wait_for(processed_block)
        self.assertEqual(self.wallet(self.user1,'funding',n),Decimal('.0000012'))
        self.assertEqual(self.wallet(self.user2,'funding',n),Decimal('.0000003'))
        for token,index in [(self.user1,0),(self.user2,1)]:
            receipts=self.history(n,token)['items']
            self.assertEqual([(r['txid'],r['index']) for r in receipts],[(transfer,index)])
        self.f.verify(self.user1,n,miner,422)
        self.node.heights[n]+=95
        self.wait_for(lambda:self.wallet(self.user1,'funding',n)==Decimal('.0000032'))
        sol=self.allocate('SOL')
        with self.node.lock:
            for _ in range(105):self.node.create('SOL',sol,10)
        self.wait_for(lambda:self.wallet(self.user1,'funding','SOL')==Decimal('.00000105'),45)
        self.f.stop();self.f.start()
        self.node.create('SOL',sol,10);self.wait_for(lambda:self.wallet(self.user1,'funding','SOL')==Decimal('.00000106'))
        first=self.history('SOL',limit=100);second=self.history('SOL',limit=100,before=first['next'])
        self.assertEqual(len({r['txid'] for r in first['items']+second['items']}),106)
