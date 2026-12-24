"""Same-size perpetual reversals. Private per-test signed ledgers with external maker orders."""
import uuid
import sqlite3
from contextlib import closing
from native_fixture import NativeFixture
from test_ledger_recovery import command as audit_copy
import test_perp_bnb_fees as bnb
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
from decimal import Decimal as D

from test_platform import PlatformCase
import test_trade_commissions as fees
from test_c2c_incoming import second_service

ROOT='/positions/reversals'

def command(q):
    return dict(kind='position_reverse',contract=q['terms']['request']['contract'],stamp=q['stamp'],terms=q['terms'])


class Reversals(PlatformCase):
    setUpClass=classmethod(lambda cls:None)
    trader=fees.TradingCommissions.trader
    sql=fees.TradingCommissions.sql
    publish=fees.TradingCommissions.publish
    policy=fees.TradingCommissions.policy

    def setUp(self):
        fees.TradingCommissions.setUp(self)
        self.a,self.uid=self.trader('original-long',2000,wallet='futures')
        self.b,self.peer=self.trader('original-short',2000,wallet='futures')
        self.m,_=self.trader('outside-maker',4000,wallet='futures')
        self.wait_for(lambda:(self.f.api('/market?venue=perp&symbol=SOL')['mark'] or {}).get('fresh'))

    def order_at(self,owner,side,q=1,p=100,**kw):
        return self.order(owner,side,q,p,sym='SOL',venue='perp',leverage=10,**kw)['id']

    def start(self,q=1):
        self.order_at(self.a,'buy',q)
        self.order_at(self.b,'sell',q)
        self.lot=self.f.api('/positions/risk?symbol=SOLUSDT',self.a)['selected']['id']
        return self.lot

    def preview(self,who=None,want=200,**kw):
        args=dict(contract=self.lot,leverage=5,bandBps=100)
        return self.f.api(ROOT+'/preview',who or self.a,{**args,**kw},want=want)

    def submit(self,q,who=None,nonce=None,want=200,server=None):
        return (server or self.f).api('/command',who or self.a,command(q),nonce or uuid.uuid4().hex,want=want)

    def snapshot(self):
        return [self.sql('SELECT * FROM '+table+' ORDER BY 1,2') for table in [
            'wallets','orders','contracts','fills','movements','perp_close_receipts','position_reversals',
            'position_reverse_lots','trade_fill_fees','vip_entries','xlan_settlements','exit_plans','depth_books']]

    def audit(self,n):
        report=self.f.api('/staff/ledger/audit',self.admin)
        self.assertEqual((report['positionReversals'],report['mismatches']),(n,0),report)
        for k in ['audit-wallets','audit-perp-closes','audit-trade-fees','audit-support','audit-funding','audit-order-limits']:
            self.f.cli(k)

    def test_split_long_to_short_full_preview_orders_and_lot_history(self):
        origin=self.start()
        self.publish(0,1000,'perp','SOL')
        self.f.cmd(self.a,'set_xlan_mode',mode='earn',expected='0')
        for q,p in [('.4',101),('.8',100),('.8',99)]:
            self.order_at(self.m,'buy',q,p)
        before=self.snapshot()
        prev=self.preview()
        self.assertEqual(self.snapshot(),before)
        t=prev['terms']
        self.assertEqual((t['direction'],t['close']['average'],t['open']['average']),('short','100.4','99.2'))
        self.assertEqual((t['close']['pnl'],t['close']['fee'],t['open']['fee']),('0.4','0.1004','0.0992'))
        self.assertEqual((t['close']['margin'],t['open']['margin']),('10','19.84'))
        key=uuid.uuid4().hex
        r=self.submit(prev,nonce=key)
        self.assertEqual(self.submit(prev,nonce=key),r)
        self.assertEqual(r['terms'],prev['terms'])
        self.assertEqual(self.wallet(self.a,'futures'),D('1980.3604'))
        self.assertEqual(self.wallet(self.a,'futures',field='held'),D('19.84'))
        self.assertEqual(self.wallet(self.a,asset='XLAN'),D('0.00998'))
        self.assertEqual([m['quantity'] for m in r['lots']],['0.2','0.8'])
        self.assertEqual(self.sql("select state from contracts where id=?",(origin,)),[('settled',)])
        for lot in r['lots']:
            self.assertEqual(self.sql("select seller,state from contracts where id=?",(lot['id'],)),[(self.uid,'open')])
        for order in (r['closeOrder'],r['openOrder']):
            self.assertEqual(self.f.api('/orders/receipt?order='+order,self.a)['detail']['reversal'],r['id'])
        triggers=[self.f.api('/positions/margin?contract='+l['id'],self.a)['ownTrigger'] for l in r['lots']]
        self.assertEqual([l['ownTrigger'] for l in r['lots']],triggers)
        self.assertEqual(D(t['nearestTrigger']),min(map(D,triggers)))
        for ref in [r['id'],origin,r['closeOrder'],r['openOrder'],r['lots'][0]['id']]:
            item=self.f.api(ROOT+'?reference='+ref,self.a)['items'][0]
            item.pop('seq')
            self.assertEqual(item,r)
        self.audit(1)

    def test_short_to_long_ignores_own_maker_and_honors_both_bounds(self):
        self.start()
        own=self.order_at(self.b,'sell',2,99)
        self.preview(self.b,want=422)
        for p in [99,101]:self.order_at(self.m,'sell',1,p)
        r=self.submit(self.preview(self.b),self.b)
        t=r['terms']
        self.assertEqual((t['side'],t['direction'],t['price'],t['close']['pnl'],t['open']['margin']),('short','long','101','1','20.2'))
        self.assertEqual(self.sql('select state,remaining from orders where id=?',(own,)),[('open',200000000)])
        self.audit(1)
# Additional cases exercise the outer transaction, including the second leg.
    def test_no_liquidity_or_failed_second_leg_never_closes_original(self):
        self.start()
        self.preview(want=422)
        self.order_at(self.m,'buy',1)
        before=self.snapshot()
        self.preview(want=422)
        self.assertEqual(self.snapshot(),before)
        tail=self.order_at(self.m,'buy',1,99)
        q=self.preview()
        self.f.cmd(self.m,'cancel_order',id=tail)
        before=self.snapshot()
        self.submit(q,want=422)
        self.assertEqual(before,self.snapshot())
        self.order_at(self.m,'buy',1,99)
        q=self.preview()
        self.sql("CREATE TRIGGER fail_after_open BEFORE INSERT ON position_reverse_lots BEGIN SELECT RAISE(ABORT,'test'); END")
        before=self.snapshot()
        key=uuid.uuid4().hex
        self.submit(q,want=500,nonce=key)
        self.assertEqual(before,self.snapshot())
        self.sql("DROP TRIGGER fail_after_open")
        self.submit(q,nonce=key)
        self.audit(1)

    def test_authenticity_permissions_pending_close_and_guard(self):
        self.start()
        self.order_at(self.m,'buy',2)
        self.f.api(ROOT,want=401)
        for who in [self.m,self.agent,self.admin]:
            self.preview(who,want=422)
        for k,v in [('leverage',4),('bandBps',101),('contract','unknown'),('side','buy')]:
            self.preview(**{k:v},want=422)
        c=self.order_at(self.a,'sell','.1',104,intent='close',contract=self.lot)
        self.preview(want=422)
        self.f.cmd(self.a,'cancel_order',id=c)
        q=self.preview()
        self.submit(q,self.b,want=422)
        for k,v in [('direction','long'),('quantity','0.1'),('expiresMs',q['terms']['expiresMs']+1)]:
            fake=deepcopy(q);fake['terms'][k]=v
            self.submit(fake,want=422)
        self.f.cmd(self.a,'position_exit',symbol='SOL',contract=self.lot,workingType='mark',sizeMode='all',
                   takeProfit={'trigger':'104','execution':'market'},stopLoss={'trigger':'98','execution':'market'})
        self.submit(q,want=422)
        q=self.preview()
        self.assertEqual(q['terms']['stops'],1)
        state=self.f.api('/positions/guard?contract='+self.lot,self.a)
        self.f.cmd(self.a,'position_guard',contract=self.lot,mode='auto',cap='15',keepFree='5',stamp=state['policy']['stamp'])
        self.submit(q,want=422)
        q=self.preview()
        self.assertEqual(q['terms']['guard'],'auto')
        r=self.submit(q)
        fresh=self.f.api('/positions/guard?contract='+r['lots'][0]['id'],self.a)
        self.assertEqual(fresh['policy']['mode'],'off')
        self.assertEqual(self.sql("SELECT state FROM exit_plans WHERE uid=?",(self.uid,)),[('expired',)])
        self.assertEqual(self.sql("SELECT COUNT(*) FROM exit_plans WHERE contract_id=?",(r['lots'][0]['id'],)),[(0,)])
        self.audit(1)

    def test_scope_ticket_privacy_and_abandon_before_delivery(self):
        self.start()
        self.order_at(self.m,'buy',2)
        q=self.preview()
        nonce=uuid.uuid4().hex
        closed=self.f.api(ROOT+'/resolve',self.a,command(q),nonce)
        self.assertEqual(closed['status'],'abandoned')
        self.submit(q,nonce=nonce,want=(409,422))
        nonce=uuid.uuid4().hex
        q=self.preview()
        r=self.submit(q,nonce=nonce)
        self.assertEqual(self.f.api(ROOT+'/resolve',self.a,command(q),nonce)['item'],r)
        self.assertEqual(self.f.api(ROOT+'?reference='+r['id'],self.b)['items'],[])
        self.f.api(ROOT+'?uid='+self.uid,self.b,want=422)
        for token in (self.agent,self.a):
            self.f.api(ROOT+'?scope=platform',token,want=403)
        self.assertEqual(self.f.api(ROOT+'?scope=platform&uid='+self.uid,self.admin)['items'][0]['id'],r['id'])
        ref=dict(type='position_reverse',id=r['id'])
        self.f.cmd(self.b,'ticket',receipt=ref,body='其他账户的持仓',want=422)
        ticket=self.f.cmd(self.a,'ticket',receipt=ref,body='请核对平仓及新仓成交')['id']
        path='/tickets/'+ticket+'/messages'
        self.assertIsNone(self.f.api(path,self.agent)['caseReceipt'])
        self.f.cmd(self.agent,'claim_ticket',id=ticket)
        card=self.f.api(path,self.agent)['caseReceipt']['current']
        self.assertEqual((card['openOrder'],card['closeOrder']),(r['openOrder'],r['closeOrder']))
        self.assertFalse({'terms','before','freeBefore','heldBefore','lots','owner','revision'} & card.keys())
        self.assertEqual(self.f.api('/tickets/records?type=position_reverse',self.a)['items'][0]['key'],ref)
        self.audit(1)
# Competing Rust processes share the ledger and command journal.
    def test_signed_retries_two_processes_and_second_reversal(self):
        self.start()
        self.order_at(self.m,'buy',2)
        first=self.preview()
        duplicate=self.preview()
        key=uuid.uuid4().hex
        with second_service(self.f) as other,ThreadPoolExecutor(6) as pool:
            results=list(pool.map(lambda n:self.submit(first,server=[self.f,other][n%2],nonce=key),range(6)))
        self.assertTrue(all(x==results[0] for x in results))
        self.assertEqual(self.sql("SELECT COUNT(*) FROM position_reversals"),[(1,)])
        self.submit(duplicate,want=422)
        self.lot=results[0]['lots'][0]['id']
        self.order_at(self.m,'sell',2)
        reverse=self.submit(self.preview(leverage=10))
        self.assertEqual(reverse['direction'],'long')
        self.assertEqual(reverse['terms']['priorLeverage'],5)
        self.assertEqual(self.wallet(self.a,'futures'),1990)
        self.assertEqual(self.wallet(self.a,'futures',field='held'),10)
        self.audit(2)

    def test_changed_price_fee_wallet_and_freeze_reject_stale_review(self):
        self.start()
        first=self.order_at(self.m,'buy',2,100)
        q=self.preview()
        self.f.cmd(self.m,'cancel_order',id=first)
        self.order_at(self.m,'buy',2,99)
        before=self.snapshot()
        self.submit(q,want=422)
        self.assertEqual(self.snapshot(),before)
        q=self.preview()
        self.publish(0,100,'perp','SOL')
        self.submit(q,want=422)
        q=self.preview()
        self.move(self.a,'funding',10,source='futures')
        self.submit(q,want=422)
        q=self.preview()
        self.f.cmd(self.admin,'user_control',target=self.uid,field='frozen',value=True,reason='反手确认期间冻结测试')
        self.preview(want=(403,422))
        self.submit(q,want=(403,422))
        self.assertEqual(self.sql("SELECT state FROM contracts WHERE id=?",(self.lot,)),[('open',)])
        self.audit(0)
# A single paid close can change the tier before the new position opens.
    def test_vip_threshold_on_close_and_xlan_paid_on_open(self):
        self.start(50)
        self.publish(0,1000,'perp','SOL')
        self.f.cmd(self.admin,'set_vip_program',active=True,version=1,expected='0')
        self.f.cmd(self.a,'set_xlan_mode',mode='earn',expected='0')
        self.order_at(self.m,'buy',100)
        q=self.preview()
        t=q['terms']
        self.assertEqual((t['close']['xlanDelta'],t['close']['vipUsdt'],t['open']['vipUsdt']),('0.25','0','0.25'))
        self.assertEqual(self.wallet(self.a,asset='XLAN'),0)
        r=self.submit(q)
        self.assertEqual(self.f.api('/fees/vip',self.a)['items'][0]['order'],r['openOrder'])
        self.assertEqual(self.wallet(self.a),D('0.25'))
        self.assertEqual(self.wallet(self.a,asset='XLAN'),D('0.5'))
        self.assertEqual(self.wallet(self.a,'futures'),990)
        self.audit(1)

    def test_reversal_futures_bnb_does_not_double_deduct_usdt(self):
        self.node=NativeFixture(self.f)
        self.addCleanup(self.node.close)
        bnb.FuturesBnbFees.bnb(self,self.a,self.uid)
        self.start()
        self.publish(0,1000,'perp','SOL')
        bnb.FuturesBnbFees.setting(self,self.a)
        self.wait_for(lambda:(self.f.api('/market?venue=spot&symbol=BNB')['mark'] or {}).get('fresh'))
        self.order_at(self.m,'buy',2)
        q=self.preview()
        a,b=q['terms']['close'],q['terms']['open']
        self.assertEqual((a['fee'],b['fee']),('0','0'))
        paid=D(a['bnbFee'])+D(b['bnbFee'])
        self.assertGreater(paid,0)
        self.submit(q)
        self.assertEqual(self.wallet(self.a,'futures'),1980)
        self.assertEqual(self.wallet(self.a,'futures','BNB'),1-paid)
        self.audit(1)

    def test_locked_evidence_and_independent_backup_mismatch_rejection(self):
        self.start()
        self.order_at(self.m,'buy',2)
        self.submit(self.preview())
        self.audit(1)
        with self.assertRaises(sqlite3.IntegrityError):
            self.sql("UPDATE position_reverse_lots SET margin=margin+1")
        for k,sql in enumerate([
            "UPDATE position_reverse_lots SET margin=margin+1",
            "UPDATE position_reversals SET quantity=quantity+1",
            "UPDATE commands SET fingerprint='missing' WHERE nonce IN (SELECT nonce FROM position_reversals)",
            "UPDATE position_reversals SET receipt=json_set(receipt,'$.terms.open.margin','77')",
            "DELETE FROM position_reverse_lots",
            "DROP TABLE position_reversals",
        ]):
            path=self.f.path/f'reversal-{k}.sqlite3'
            with closing(sqlite3.connect(self.f.db)) as src,closing(sqlite3.connect(path)) as db,db:
                src.backup(db)
                for t in ['reversal_lot_fixed','reversal_fixed','reversal_lot_keep']:db.execute('DROP TRIGGER '+t)
                db.execute(sql)
            audit_copy(self.f,'audit-wallets',db=path,ok=False)

    def test_open_leg_65_makers_rolls_back_then_64_commit_and_audit(self):
        self.start(65)
        self.order_at(self.m,'buy',65)
        makers=[self.order_at(self.m,'buy') for _ in range(65)]
        before=self.snapshot()
        self.assertIn('64',self.preview(want=422)['error'])
        self.assertEqual(before,self.snapshot())
        for order in makers[-2:]:
            self.f.cmd(self.m,'cancel_order',id=order)
        self.order_at(self.m,'buy',2)
        q=self.preview()
        self.assertEqual((q['terms']['close']['count'],q['terms']['open']['count']),(1,64))
        trade=self.submit(q)
        self.assertEqual(len(trade['lots']),64)
        self.assertEqual(sum(D(l['quantity']) for l in trade['lots']),65)
        self.assertEqual(self.wallet(self.a,'futures',field='held'),1300)
        self.audit(1)

    def test_live_mark_inside_original_band_still_rechecks_each_fill(self):
        self.start()
        self.order_at(self.m,'buy',1,100)
        self.order_at(self.m,'buy',1,99)
        q=self.preview()
        self.assertEqual(q['terms']['low'],'99')
        self.f.perp_prices['SOL']='100.1'
        self.wait_for(lambda:self.f.api('/market?venue=perp&symbol=SOL')['mark']['price']=='100.1',30)
        before=self.snapshot()
        self.submit(q,want=422)
        self.assertEqual(before,self.snapshot())
        self.assertEqual(self.sql("SELECT state FROM contracts WHERE id=?",(self.lot,)),[('open',)])
        self.audit(0)

    def test_no_collateral_for_fresh_position_preserves_long_and_old_margin(self):
        self.start(50)
        self.order_at(self.m,'buy',100)
        before=self.snapshot()
        self.preview(want=422,leverage=1)
        self.assertEqual(self.snapshot(),before)
        self.assertEqual(self.wallet(self.a,'futures',field='held'),500)
        self.audit(0)
