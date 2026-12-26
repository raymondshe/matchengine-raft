"""Real matching, private VIP receipts, dual-entry refunds and offline replay."""
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from datetime import datetime, timedelta, timezone
from decimal import Decimal as D

from test_platform import PlatformCase
import test_trade_commissions as fees
import test_account_statements as statements
import test_bnb_fees as bnb_cases
from test_c2c_incoming import second_service
from test_ledger_recovery import command

PATH='/fees/vip'
DESK=PATH+'?scope=platform'
ACTION='set_vip_program'

class Rewards(PlatformCase):
    setUpClass=classmethod(lambda cls:None)
    setUp=fees.TradingCommissions.setUp
    trader=fees.TradingCommissions.trader
    policy=fees.TradingCommissions.policy
    publish=fees.TradingCommissions.publish
    audit_fees=fees.TradingCommissions.audit_fees
    sql=fees.TradingCommissions.sql
    raw=statements.AccountStatements.raw
    records=statements.AccountStatements.records
    ready=statements.AccountStatements.ready

    def enable(self,active=True,**kw):
        p=self.f.api(DESK,self.admin)['policy']
        return self.f.cmd(self.admin,ACTION,active=active,version=1,expected=p['revision'],**kw)

    def start(self):
        self.b,self.uid=self.trader('vip-buyer',3000)
        self.s,self.sid=self.trader('vip-seller',2,'ETH')
        self.publish(500,1000)
        self.f.cmd(self.b,'set_xlan_mode',expected='0',mode='earn')
        self.wait_for(lambda:(self.f.api('/market?venue=spot&symbol=ETH')['mark'] or {}).get('fresh'))

    def buy(self,qty='.5',**fields):
        self.order(self.s,'sell',qty,2000)
        return self.order(self.b,'buy',qty,2000,**fields)

    def page(self,query=''):
        return self.f.api(PATH+query,self.b)

    def audit(self,count):
        fees=self.audit_fees()['vip']
        report=self.f.api('/staff/ledger/audit',self.admin)
        self.assertEqual((fees['credits'],report['vipCredits'],report['mismatches']),(count,count,0),report)
        for check in ['audit-wallets','audit-support','audit-spot-settlements']:
            self.f.cli(check)
        return fees

    def test_crossing_on_split_then_posted_fee_proof_and_ticket(self):
        self.start()
        self.enable()
        for qty in ['.5','.1']:self.order(self.s,'sell',qty,2000)
        oid=self.order(self.b,'buy','.6',2000)['id']
        page=self.page()
        now,first=page['items']
        self.assertEqual((first['volume'],first['xlan'],first['level'],first['state']),('1000','0',0,'counted'))
        self.assertEqual((now['spot'],now['xlan'],now['level'],now['percent']),('1000','0.05',1,5))
        self.assertEqual((now['basis'],now['amount'],now['asset']),('0.0001','0.000005','ETH'))
        self.assertEqual(self.wallet(self.b,asset='ETH'),D('0.000005'))
        self.assertEqual(self.wallet(self.b,'spot','ETH'),D('0.5994'))
        self.assertEqual(page['summary']['progress']['spot'],'1200')
        self.assertEqual(page['summary']['progress']['expires']['atMs'],first['atMs']+2592000000)
        self.assertEqual(self.page('?reference='+oid)['items'],page['items'])
        self.assertEqual(self.page('?market=spot&credits=true')['items'],[now])
        self.assertEqual(self.page('?market=perp')['items'],[])
        self.assertEqual(self.page('?before='+now['seq'])['items'],[first])
        for path in ['/orders/receipt?order='+oid,'/orders/executions?limit=5']:
            row=self.f.api(path,self.b)['items'][0]
            self.assertEqual(row['commission']['vip']['id'],now['id'])
        desk_entry=self.f.api('/fees/entries?venue=spot&symbol=ETH',self.admin)['items']
        self.assertEqual(next(x for x in desk_entry if x['order']==oid)['vip']['id'],now['id'])
        ref={'type':'vip','id':now['id']}
        self.f.cmd(self.s,'ticket',receipt=ref,body='别人的会员权益',want=422)
        id=self.f.cmd(self.b,'ticket',receipt=ref,body='核对这笔手续费')['id']
        thread='/tickets/'+id+'/messages'
        self.assertIsNone(self.f.api(thread,self.agent)['caseReceipt'])
        self.f.cmd(self.agent,'claim_ticket',id=id)
        proof=self.f.api(thread,self.agent)['caseReceipt']['current']
        self.assertEqual(proof['movement'],now['movement'])
        self.assertFalse({'uid','spot','perp','xlan','debit'}&proof.keys())
        self.assertEqual(self.f.api('/tickets/records?type=vip',self.b)['items'][0]['key'],ref)
        desk=self.f.api(DESK+'&uid='+self.uid+'&reference='+now['id'],self.admin)
        self.assertEqual(desk['items'][0]['uid'],self.uid)
        self.assertTrue(desk['items'][0]['debit'])
        self.assertEqual(self.audit(1)['entries'],4)
        self.user1=self.b
        today=datetime.now(timezone(timedelta(hours=8))).date().isoformat()
        q=dict(kind='trades',asset='ETH',startDate=today,endDate=today)
        item=self.f.api('/statements',self.b,q,uuid.uuid4().hex)['item']
        rows=self.records(self.ready(item['id']))
        self.assertEqual((rows[-1]['VIP等级'],rows[-1]['VIP返费'],rows[-1]['VIP返费资产'],rows[-1]['VIP凭证']),('1','0.000005','ETH',now['id']))

    def test_all_tiers_paid_real_lots_level_read_scope_and_no_credit_for_zero_fees(self):
        self.b,self.uid=self.trader('vip-large',5100000)
        self.s,self.sid=self.trader('vip-inventory',2600,'ETH')
        self.f.cmd(self.b,'set_xlan_mode',expected='0',mode='earn')
        self.f.api(PATH+'/level',want=401)
        self.f.api(PATH+'/level',self.agent,want=422)
        self.assertIsNone(self.f.api(PATH+'/level',self.b)['progress'])
        self.enable()
        self.buy('.5')
        self.assertEqual(self.page()['summary']['count'],'0')
        self.publish(0,1000)
        self.wait_for(lambda:(self.f.api('/market?venue=spot&symbol=ETH')['mark'] or {}).get('fresh'))
        for i,(qty,rate) in enumerate([('.5',5),('4.5',8),('45',12),('450',16),('2000',20)],1):
            self.buy(qty)
            r=self.f.api(PATH+'/level',self.b)
            self.assertEqual((r['owner'],r['progress']['level'],r['progress']['percent']),(self.uid,i,rate))
            self.assertEqual(self.page()['items'][0]['level'],i-1)
        self.buy('.1')
        self.assertEqual(self.page()['items'][0]['amount'],'0.00002')
        self.assertEqual(self.f.api(PATH,self.s)['items'],[])
        self.assertEqual(self.page()['summary']['progress']['spot'],'5000200')
        self.audit(5)

    def test_dust_and_paging_are_exact_and_scoped(self):
        self.start()
        self.enable()
        self.buy()
        self.publish(0,4)
        for n in range(22):
            self.buy('.0025')
        page=self.page()
        self.assertEqual(len(page['items']),20)
        self.assertTrue(all(r['state']=='dust' and r['movement'] is None and r['amount']=='0' for r in page['items']))
        following=self.page('?before='+page['next']+'&limit=20')
        self.assertEqual(len(following['items']),3)
        self.assertEqual(len({r['id'] for r in page['items']+following['items']}),23)
        self.assertEqual(self.page('?credits=true')['items'],[])
        self.audit(0)

    def test_after_xlan_burn_rebate_uses_net_and_next_fill_downgrades(self):
        self.start()
        self.enable()
        self.buy()
        current=self.f.api('/fees/xlan',self.b)
        self.f.cmd(self.b,'set_xlan_mode',mode='auto',expected=current['revision'])
        self.buy('.1')
        r=self.page()['items'][0]
        self.assertEqual((r['level'],r['xlanOffset'],r['basis'],r['amount']),(1,'0.00002','0.00008','0.000004'))
        self.assertEqual(self.wallet(self.b,asset='ETH'),D('0.000024'))
        self.assertEqual(self.wallet(self.b,asset='XLAN'),D('0.01'))
        self.assertEqual(self.page()['summary']['progress']['level'],0)
        self.buy('.1')
        self.assertEqual(self.page()['items'][0]['state'],'counted')
        self.audit(1)

    def test_opt_in_policy_pauses_future_volume_and_round_trip(self):
        self.start()
        self.assertFalse(self.page()['policy']['active'])
        self.buy('.1')
        self.assertEqual(self.page()['items'],[])
        self.f.api(PATH,want=401)
        for token in (self.b,self.agent):
            self.f.api(DESK,token,want=403)
            self.f.cmd(token,ACTION,version=1,active=True,expected='0',want=403)
        self.f.api(PATH+'?uid='+self.uid,self.s,want=422)
        self.f.cmd(self.admin,ACTION,version=1,active=True,expected='0',percent=80,want=422)
        key=uuid.uuid4().hex
        def change(f):
            return f.cmd(self.admin,ACTION,version=1,active=True,expected='0',nonce=key)
        with second_service(self.f) as peer,ThreadPoolExecutor(2) as pool:
            results=list(pool.map(change,[self.f,peer]))
        self.assertEqual(results[0],results[1])
        self.f.cmd(self.admin,ACTION,version=1,active=False,expected='0',want=422)
        self.buy()
        self.enable(False)
        self.buy('.1')
        self.assertEqual(self.page()['summary']['progress']['spot'],'1000')
        self.assertEqual(self.wallet(self.b,asset='ETH'),0)
        self.enable()
        self.buy('.1')
        self.assertEqual(self.wallet(self.b,asset='ETH'),D('0.000005'))
        self.f.stop()
        self.f.start()
        self.assertEqual(change(self.f),results[0])
        self.assertEqual(self.page()['policy']['revision'],'3')
        self.assertEqual(self.f.api(PATH+'?reference='+self.page()['items'][0]['id'],self.s)['items'],[])
        self.audit(1)

    def test_admin_factor_cannot_be_reused_or_leaked_to_receipt(self):
        from authenticator_fixture import enable,otp,setup
        f=self.f
        factor=setup(f,self.admin,f.staff['平台管理员'])
        self.assertTrue(enable(f,self.admin,factor)['enabled'])
        self.assertTrue(f.api(DESK,self.admin)['authenticatorRequired'])
        nonce=uuid.uuid4().hex
        self.enable(nonce=nonce,want=428)
        self.enable(nonce=nonce,verification={'authenticatorCode':'bad'},want=422)
        proof=dict(authenticatorCode=otp(factor['setupKey']))
        p=self.enable(nonce=nonce,verification=proof)
        self.assertEqual(f.cmd(self.admin,ACTION,active=True,expected='0',version=1,nonce=nonce),p)
        self.enable(False,verification=proof,want=422)
        self.assertTrue(f.api(DESK,self.admin)['policy']['active'])
        self.audit(0)

    def test_failed_credit_rollback_then_retry_records_one_benefit(self):
        self.start()
        self.enable()
        self.buy()
        maker=self.order(self.s,'sell','.1',2000)['id']
        nonce=uuid.uuid4().hex
        self.sql("""CREATE TRIGGER break_credit BEFORE INSERT ON movements WHEN NEW.reason='VIP成交返费'
                    BEGIN SELECT RAISE(ABORT,'test rebate credit failed'); END""")
        order=dict(venue='spot',symbol='ETH',side='buy',price='2000',quantity='.1',type='limit')
        self.f.cmd(self.b,'order',nonce=nonce,want=500,**order)
        self.assertEqual(self.sql('SELECT remaining FROM orders WHERE id=?',(maker,)),[(10000000,)])
        self.assertEqual(self.wallet(self.b,asset='XLAN'),D('.05'))
        self.assertEqual(self.page()['summary']['count'],'1')
        self.sql('DROP TRIGGER break_credit')
        def buy(f):return f.cmd(self.b,'order',nonce=nonce,**order)
        with second_service(self.f) as peer,ThreadPoolExecutor(2) as pool:
            results=list(pool.map(buy,[peer,self.f]))
        self.assertEqual(results[0],results[1])
        self.assertEqual(self.wallet(self.b,asset='ETH'),D('.000005'))
        self.audit(1)

    def test_perp_route_open_and_reduce_with_own_receipt(self):
        a,uid=self.trader('vip-perp',3000,wallet='futures')
        s,_=self.trader('vip-liquidity',3000,wallet='futures')
        self.b=a
        self.enable()
        self.publish(500,1000,venue='perp')
        self.f.cmd(a,'set_xlan_mode',mode='earn',expected='0')
        self.wait_for(lambda:(self.f.api('/market?venue=perp&symbol=ETH')['mark'] or {}).get('fresh'))
        fields=dict(venue='perp',leverage=5)
        self.order(s,'sell',2.5,2000,**fields)
        self.order(a,'buy',2.5,2000,**fields)
        progress=self.page()['summary']['progress']
        self.assertEqual((progress['level'],progress['spot'],progress['perp']),(1,'0','5000'))
        self.order(s,'sell','.2',2000,**fields)
        self.order(a,'buy','.2',2000,**fields)
        self.assertEqual(self.wallet(a),D('0.02'))
        self.assertEqual(self.page()['items'][0]['basis'],'0.4')
        self.assertEqual(self.page('?market=perp&credits=true')['items'][0]['amount'],'0.02')
        lot=self.f.api('/positions/risk?symbol=ETHUSDT',a)['selected']['id']
        book,_=self.trader('vip-perp-close',500,wallet='futures')
        self.order(book,'buy','.2',2000,**fields)
        self.order(a,'sell','.2',2000,contract=lot,intent='close',**fields)
        self.assertEqual(self.page()['items'][0]['intent'],'close')
        self.assertEqual(self.wallet(a),D('.04'))
        self.audit(2)

    def test_tampered_volume_fee_and_snapshot_are_detected_by_both_audits(self):
        self.start()
        self.enable()
        self.buy()
        self.buy('.1')
        self.audit(1)
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("UPDATE vip_entries SET tier=4")
        for k,sql in enumerate([
            "UPDATE vip_entries SET xlan=xlan+1",
            "UPDATE vip_entries SET tier=2 WHERE tier=1",
            "UPDATE vip_entries SET spot_window='0'",
            "UPDATE vip_entries SET volume=volume+1",
            "UPDATE vip_rebates SET refund=refund-1 WHERE refund>0",
            "UPDATE movements SET ref='wrong' WHERE reason='VIP成交返费'",
            "UPDATE commands SET fingerprint='bad' WHERE nonce IN (SELECT nonce FROM vip_policies)",
            "DELETE FROM vip_rebates",
            "DROP TABLE vip_entries"
        ]):
            path=self.f.path/f'vip-error-{k}.sqlite3'
            with closing(sqlite3.connect(self.f.db)) as source,closing(sqlite3.connect(path)) as db,db:
                source.backup(db)
                for trigger in ['vip_entry_lock','vip_rebate_lock','vip_keep_rebate']:
                    db.execute('DROP TRIGGER '+trigger)
                db.execute(sql)
            for check in ['audit-wallets','audit-trade-fees']:
                command(self.f,check,db=path,ok=False)


class SettledBnb(PlatformCase):
    legacy_lan=False
    setUpClass=classmethod(lambda cls:None)
    setUp=bnb_cases.BnbFees.setUp
    rates=bnb_cases.BnbFees.rates
    bnb=bnb_cases.BnbFees.bnb
    audit=bnb_cases.BnbFees.audit
    setting=bnb_cases.BnbFees.setting
    match=bnb_cases.BnbFees.match
    enable=Rewards.enable
    page=Rewards.page
    sql=fees.TradingCommissions.sql

    def test_spot_bnb_and_delayed_isolated_bnb_are_only_refunded_after_payment(self):
        self.enable()
        self.credit(self.b,700)
        self.move(self.b,'spot',700)
        self.bnb(self.b)
        self.f.cmd(self.b,'set_xlan_mode',expected='0',mode='earn')
        self.order(self.s,'sell','.5',2000)
        self.order(self.b,'buy','.5',2000)
        self.setting(self.b)
        self.match()
        self.match('margin:ETH')
        self.wait_for(lambda:len(self.page('?credits=true')['items'])==2)
        rows=self.page('?credits=true')['items']
        self.assertEqual([x['wallet'] for x in rows],['margin:ETH','spot'])
        for r in rows:
            self.assertEqual((r['bnb'],r['asset'],r['basis'],r['amount']),('applied','BNB','0.000375','0.00001875'))
        self.assertEqual(self.wallet(self.b,asset='BNB'),D('.0000375'))
        self.assertEqual(self.wallet(self.b,'margin:ETH','ETH'),D('.1'))
        self.assertEqual(self.wallet(self.b,asset='ETH'),0)
        self.assertEqual(self.wallet(self.b,asset='XLAN'),D('.05'))
        self.audit()
