"""Signed HTTP tests using a disposable server, wallets and local RPC fixtures."""
import uuid
import json
from contextlib import closing
from test_account_stream import SNAPSHOT, PrivateSocket
from datetime import datetime, timedelta, timezone
import test_account_statements as statements
from decimal import Decimal as D
from concurrent.futures import ThreadPoolExecutor

import test_trade_commissions as fees
from test_platform import PlatformCase


class PlatformCredits(PlatformCase):
    setUpClass = classmethod(lambda cls: None)
    setUp = fees.TradingCommissions.setUp
    trader = fees.TradingCommissions.trader
    publish = fees.TradingCommissions.publish
    policy = fees.TradingCommissions.policy
    sql = fees.TradingCommissions.sql
    audit_fees = fees.TradingCommissions.audit_fees

    ready = statements.AccountStatements.ready
    records = statements.AccountStatements.records
    raw = statements.AccountStatements.raw

    def test_shared_execution_projection_ledger_and_trade_exports(self):
        self.spot()
        self.user1=self.b
        self.choose(self.b,'auto')
        self.match()
        buy=self.match()
        last=self.page(self.b)['items'][0]
        order=self.f.api('/orders/receipt?order='+buy,self.b)['items'][0]['commission']
        feed=self.f.api('/orders/executions?limit=5',self.b)['items'][0]['commission']
        desk=self.f.api('/fees/entries?venue=spot&symbol=ETH',self.admin)['items']
        self.assertEqual(order,feed)
        self.assertEqual(order['xlan'],next(r for r in desk if r['order']==buy)['xlan'])
        self.assertEqual(order['xlan']['id'],last['id'])
        today=datetime.now(timezone(timedelta(hours=8))).date().isoformat()
        def export(kind,asset):
            q=dict(kind=kind,asset=asset,startDate=today,endDate=today)
            item=self.f.api('/statements',self.b,q,uuid.uuid4().hex)['item']
            return self.records(self.ready(item['id']))
        rows=export('ledger','XLAN')
        self.assertEqual([r['可用变动'] for r in rows],['0.01','-0.01'])
        trades=export('trades','ETH')
        self.assertEqual(trades[-1]['抵扣返还'],'0.000005')
        self.assertEqual(trades[-1]['返还资产'],'ETH')
        self.assertEqual(trades[-1]['星澜币凭证'],last['id'])
        self.assertEqual(rows[-1]['业务编号'],last['id'])
        self.audit()

    def page(self, who, query=''):
        return self.f.api('/fees/xlan'+query, who)

    def choose(self, who, mode, **kwargs):
        return self.f.cmd(who, 'set_xlan_mode', mode=mode,
                          expected=self.page(who)['revision'], **kwargs)

    def spot(self):
        self.b,self.uid = self.trader('xlan-buyer', 1500)
        self.s,self.sid = self.trader('xlan-seller', 1, 'ETH')
        self.publish(500,1000)
        self.wait_for(lambda: (self.f.api('/market?venue=spot&symbol=ETH')['mark'] or {}).get('fresh'))

    def match(self, **fields):
        self.order(self.s,'sell','.1',2000)
        return self.order(self.b,'buy','.1',2000,**fields)['id']

    def audit(self):
        report=self.audit_fees()['xlan']
        self.f.cli('audit-wallets')
        self.f.cli('audit-support')
        return report

    def test_spot_reward_refund_authorization_support_and_restart(self):
        self.spot()
        self.match()
        self.assertEqual(self.page(self.b)['items'],[])
        self.assertEqual(self.me(self.b)['xlanPreference']['mode'],'off')
        self.f.api('/fees/xlan',want=401)
        for token in [self.b,self.agent]:
            self.f.api('/fees/xlan/admin',token,want=403)
        for token in [self.admin,self.agent]:
            self.f.cmd(token,'set_xlan_mode',mode='earn',expected='0',want=422)
        self.f.api('/fees/xlan?owner='+self.sid,self.b,want=422)
        key=uuid.uuid4().hex
        save=lambda _:self.f.cmd(self.b,'set_xlan_mode',mode='earn',expected='0',nonce=key)
        with ThreadPoolExecutor(4) as pool:
            self.assertEqual(len({r['revision'] for r in pool.map(save,range(4))}),1)
        self.f.cmd(self.b,'set_xlan_mode',mode='auto',expected='0',want=422)
        self.choose(self.s,'auto')
        self.match()
        self.assertEqual(self.page(self.b)['available'],'0.01')
        self.assertEqual(self.page(self.s)['available'],'0.005')
        self.move(self.b,'spot','.001',asset='XLAN',want=422)
        self.choose(self.b,'auto')
        buy=self.match()
        receipt=self.page(self.b,'?reference='+buy)['items'][0]
        self.assertEqual((receipt['state'],receipt['feeAsset'],receipt['delta'],receipt['refund']),
                         ('spent','ETH','-0.01','0.000005'))
        self.assertEqual(self.wallet(self.b,asset='ETH'),D('0.000005'))
        self.assertEqual(self.wallet(self.s),D('0.005'))
        self.assertEqual(self.page(self.b)['available'],'0')
        self.assertEqual(self.page(self.s,'?reference='+buy)['items'],[])
        ref={'type':'xlan','id':receipt['id']}
        self.f.api('/tickets/receipt',self.s,ref,want=422)
        self.f.api('/tickets/receipt',self.b,{**ref,'amount':'10'},want=422)
        card=self.f.api('/tickets/receipt',self.b,ref)['current']
        self.assertNotIn('balanceAfter',card)
        self.assertEqual(card['order'],buy)
        records=self.f.api('/tickets/records?type=xlan&reference='+receipt['id'],self.b)['items']
        self.assertEqual(len(records),1)
        tid=self.f.cmd(self.b,'ticket',receipt=ref,body='请核对星澜币抵扣')['id']
        path='/tickets/'+tid+'/messages'
        self.assertIsNone(self.f.api(path,self.agent)['caseReceipt'])
        self.f.cmd(self.agent,'claim_ticket',id=tid)
        self.assertEqual(self.f.api(path,self.agent)['caseReceipt']['initial'],card)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.page(self.b)['mode'],'auto')
        self.assertEqual(self.page(self.b)['items'][0],receipt)
        desk=self.page(self.admin,'/admin?owner='+self.uid)
        self.assertEqual(len(desk['items']),2)
        self.assertEqual(desk['supply'],dict(issued='0.015',burned='0.015',circulating='0',cap='100000000'))
        self.assertEqual(self.audit()['entries'],4)
        self.f.cli('audit-spot-settlements')

    def test_private_stream_scope_reconnect_and_published_schedules(self):
        self.spot()
        markets=self.page(self.b)['markets']
        self.assertEqual(len(markets),8)
        self.assertEqual([(m['venue'],m['symbol'],m['makerPpm'],m['takerPpm']) for m in markets
                           if m['revision']!='0'],[('spot','ETH',500,1000)])
        self.choose(self.b,'auto')
        self.order(self.s,'sell','.2',2000)
        def snapshot(token):
            return self.f.api(SNAPSHOT,token)
        with closing(PrivateSocket(self.f)) as buyer, closing(PrivateSocket(self.f)) as peer:
            for s,t in [(buyer,self.b),(peer,self.s)]:
                self.assertEqual(s.subscribe(s.proof(self.f,t),snapshot(t)['accountStream']['cursor'])['event'],'ready')
            self.order(self.b,'buy','.1',2000)
            mine,other=buyer.next('update'),peer.next('update')
            first=mine['executions'][0]['commission']['xlan']
            self.assertEqual(first['delta'],'0.01')
            self.assertEqual(mine['wallets'],snapshot(self.b)['wallets'])
            self.assertNotIn(first['id'],json.dumps(other))
            self.assertNotIn('xlan',other['executions'][0]['commission'])
        self.order(self.b,'buy','.1',2000)
        with closing(PrivateSocket(self.f)) as buyer:
            latest=buyer.subscribe(buyer.proof(self.f,self.b),mine['cursor'])
        self.assertEqual(latest['wallets'],snapshot(self.b)['wallets'])
        self.assertEqual(latest['executions'][0]['commission']['xlan']['refund'],'0.000005')
        self.assertEqual(self.audit()['entries'],2)

    def test_zero_fee_never_mints_and_changed_price_invalidates_audit(self):
        self.spot()
        self.choose(self.b,'earn')
        self.publish(0,0)
        self.match()
        self.assertEqual(self.page(self.b)['items'],[])
        self.publish(500,1000)
        self.match()
        self.assertEqual(self.audit()['entries'],1)
        item=self.page(self.b)['items'][0]
        changed=self.sql("UPDATE spot_reference_samples SET price=price+100000000 WHERE symbol='ETH' AND observed_ms=? RETURNING observed_ms",(item['through'],))
        self.assertEqual(changed,[(item['through'],)])
        result=self.f.api('/fees/audit',self.admin)
        self.assertGreater(result['xlan']['mismatches'],0)

    def test_perp_open_and_close_refund_does_not_change_futures_margin(self):
        long,uid=self.trader('xlan-long',100,wallet='futures')
        short,_=self.trader('xlan-short',200,wallet='futures')
        maker,_=self.trader('xlan-maker',200,wallet='futures')
        self.publish(200,500,'perp','SOL')
        self.choose(long,'auto')
        def post(u,side,**fields):
            return self.order(u,side,1,100,sym='SOL',venue='perp',leverage=10,**fields)
        post(long,'buy')
        post(short,'sell')
        self.assertEqual(self.page(long)['available'],'0.001')
        lot=self.f.api('/positions/risk?symbol=SOLUSDT',long)['selected']['id']
        post(maker,'buy')
        post(long,'sell',contract=lot,intent='close')
        self.assertEqual(self.wallet(long),D('.001'))
        self.assertEqual(self.wallet(long,'futures'),D('99.93'))
        r=self.page(long)['items'][0]
        self.assertEqual((r['intent'],r['paid'],r['refund']),('close','0.05','0.001'))
        self.assertEqual(self.audit()['entries'],2)

    def test_exit_uses_locked_fees_but_the_fill_time_election(self):
        a,_=self.trader('benefit-tp',200,wallet='futures')
        b,_=self.trader('benefit-hedge',200,wallet='futures')
        c,_=self.trader('benefit-bid',200,wallet='futures')
        rate=self.publish(100,500,'perp','SOL')['revision']
        def post(who,side,qty,price):
            return self.order(who,side,qty,price,sym='SOL',venue='perp',leverage=5)
        self.choose(a,'earn')
        post(a,'buy',1,100)
        post(b,'sell',1,100)
        lot=self.f.api('/positions/risk?symbol=SOLUSDT',a)['selected']['id']
        exit_id=self.f.cmd(a,'position_exit',symbol='SOL',contract=lot,workingType='mark',sizeMode='fixed',quantity='.5',
                    takeProfit={'trigger':'104','execution':'limit','price':'104'},
                    stopLoss={'trigger':'95','execution':'market'},feeRevision=rate)['id']
        self.choose(a,'auto')
        self.publish(100,1500,'perp','SOL')
        post(c,'buy','.5',105)
        self.f.prices['SOL']=105
        self.wait_for(lambda:self.sql('SELECT order_id FROM exit_plans WHERE id=?',(exit_id,))[0][0],35)
        profit=self.page(a)['items'][0]
        self.assertEqual((profit['paid'],profit['refund'],profit['state']),('0.02625','0.0005','spent'))
        self.assertEqual(self.wallet(a),D('.0005'))
        post(c,'buy','.5',105)
        quote=self.f.api('/positions/close-all/quote',a)
        self.f.cmd(a,'position_close_all',authorization=quote['authorization'])
        self.wait_for(lambda:self.f.api('/positions/risk?symbol=SOLUSDT',a)['count']==0)
        final=self.page(a)['items'][0]
        self.assertEqual((final['paid'],final['refund'],final['state']),('0.07875','0','earned'))
        self.assertEqual(self.audit()['entries'],3)
        self.f.cli('audit-perp-closes')
        self.f.cli('audit-exit-coverage')

    def test_margin_auto_repay_and_bnb_priority(self):
        self.spot()
        self.choose(self.b,'auto')
        self.match()
        self.move(self.b,'margin:ETH','1000',source='spot')
        self.credit(self.admin,1,native=True)
        self.f.cmd(self.admin,'fund_pool',asset='ETH',quantity='1')
        self.f.cmd(self.b,'borrow',symbol='ETH',asset='ETH',quantity='.2')
        self.match(wallet='margin',sideEffectType='AUTO_REPAY')
        self.assertEqual(self.sql("SELECT principal FROM loans WHERE uid=? AND asset='ETH'",(self.uid,))[0][0],10_010_000)
        self.assertEqual(self.wallet(self.b,asset='ETH'),D('.000005'))
        self.f.cmd(self.b,'set_bnb_fee',enabled=True,expected='0')
        self.match()
        self.assertEqual(self.page(self.b)['items'][0]['state'],'bnb')
        self.assertEqual(self.page(self.b)['earned'],'0.01')
        self.audit()

    def test_rollback_opt_out_freeze_and_audit_detection(self):
        self.spot()
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=True,reason='核对权益')
        self.choose(self.b,'auto',want=403)
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=False,reason='核对完成')
        self.choose(self.b,'auto')
        self.match()
        self.order(self.s,'sell','.1',2000)
        self.sql("""CREATE TRIGGER fail_xlan_refund BEFORE INSERT ON movements WHEN NEW.reason='星澜币抵扣返还'
                  BEGIN SELECT RAISE(ABORT,'test settlement rollback'); END""")
        body=dict(venue='spot',symbol='ETH',side='buy',type='limit',price='2000',quantity='.1',nonce=uuid.uuid4().hex)
        self.f.cmd(self.b,'order',want=500,**body)
        self.assertEqual(self.page(self.b)['available'],'0.01')
        self.assertEqual(self.audit()['entries'],1)
        self.sql('DROP TRIGGER fail_xlan_refund')
        self.f.cmd(self.b,'order',**body)
        self.f.cmd(self.b,'order',**body)
        self.choose(self.b,'off')
        self.match()
        self.assertEqual(self.audit()['entries'],2)
        self.sql("UPDATE movements SET reason='测试缺失' WHERE reason='星澜币抵扣返还'")
        self.assertGreater(self.f.api('/fees/audit',self.admin)['xlan']['mismatches'],0)
        self.assertGreater(self.f.api('/staff/ledger/audit',self.admin)['mismatches'],0)

    def test_pagination_under_new_fills_and_exact_fifth(self):
        self.spot()
        self.choose(self.s,'earn')
        self.order(self.s,'sell','.25',2000)
        for _ in range(21):
            self.order(self.b,'buy','.01',2000)
        first=self.page(self.s)
        self.assertEqual(len(first['items']),20)
        self.choose(self.s,'auto')
        self.order(self.b,'buy','.01',2000)
        self.assertEqual(self.page(self.s)['items'][0]['refund'],'0.002')
        second=self.page(self.s,'?before='+first['next'])
        self.assertEqual(len(second['items']),1)
        self.assertIsNone(second['next'])
        self.assertEqual(len({r['id'] for r in first['items']+second['items']}),21)
        self.assertEqual(self.audit()['entries'],22)
