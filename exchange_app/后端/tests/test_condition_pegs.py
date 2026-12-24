"""Funded spot stop-limit, OCO and follow-up pricing through the normal financial entry points."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
import sqlite3
import time
import uuid

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_email_security import new_device
from test_ledger_recovery import command
from test_spot_pegs import terms, ticket


def leg(trigger, mode='MARKET_PEG', offset=0, **other):
    return dict(execution='limit',trigger=str(trigger),timeInForce='GTC',**terms(mode,offset)) | other


class ConditionPegs(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a,self.aid,self.credentials=self.user('condition-peg')
        self.m,self.mid,_=self.user('peg-book')
        self.h,self.hid,_=self.user('peg-driver')
        for tok in (self.a,self.m,self.h):
            self.credit(tok,5000);self.move(tok,'spot',2000)
            self.credit(tok,2,native=True);self.move(tok,'spot',2,'ETH')
        self.order(self.m,'sell','.01',2000);self.order(self.h,'buy','.01',2000)

    def place(self, side='sell', qty='.04',want=200, **extra):
        return self.f.cmd(self.a,'spot_peg_condition',want=want,**(dict(symbol='ETH',wallet='spot',side=side,quantity=qty)|extra))

    def plan(self, pid, who=None):
        return self.f.api('/spot/conditions?id='+pid,who or self.a)['items'][0]

    def detail(self, oid, who=None):
        return self.f.api('/orders/receipt?order='+oid,who or self.a)

    def check(self, legs,samples,orders,activations=0):
        report=dict(available=True,legs=legs,samples=samples,orders=orders,listActivations=activations,mismatches=0)
        self.assertEqual(self.f.api('/spot/conditions/pegs/audit',self.admin),report)
        self.assertEqual(command(self.f,'audit-condition-pegs'),report)
        for name in ('audit-wallets','audit-spot-pegs','audit-spot-settlements','audit-order-limits','audit-margin-conditions','audit-spot-lists'):
            self.assertEqual(command(self.f,name)['mismatches'],0,name)

    def test_trigger_uses_first_qualifying_print_not_end_of_a_sweep_and_shares_the_actual_receipt(self):
        approved=self.place(stopLoss=leg(1995,offset=1))
        self.assertEqual(approved['pegLegs'],{'stopLoss':terms(offset=1)})
        self.assertEqual(approved['reserved'],'0.04')
        self.assertEqual(self.plan(approved['id'])['stopLoss']['reservePrice'],'1995')
        for price,qty in [(1995,'.01'),(1990,'.01'),(1980,'.1'),(1970,'.04')]:self.order(self.m,'buy',qty,price)
        trigger=self.order(self.h,'sell','.02',1900)
        prints=self.detail(trigger['id'],self.h)['items']
        saved=self.plan(approved['id']);sample=saved['executionPricing']
        self.assertEqual((saved['state'],sample['fill'],sample['quote']['levels'],sample['quote']['peggedPrice']),('filled',prints[-1]['seq'],['1990','1980'],'1980'))
        self.assertEqual(saved['observedPrice'],'1995')
        child=saved['order']['id']
        page=self.f.api('/orders/receipt?order='+child+'&pricingRevision=0',self.a)
        self.assertEqual(page['pricing'],sample['quote'])
        self.assertEqual(page['executionSummary']['quoteAmount'],'79.2')
        self.f.api('/orders/receipt?order='+child,self.h,want=422)
        self.f.api('/spot/conditions/pegs/audit',self.a,want=403)
        self.assertEqual(self.wallet(self.a,'spot'),D('2079.2'))
        self.check(1,1,1)

    def test_empty_at_trigger_excludes_intratrade_aggressor_and_releases_hold(self):
        p=self.place(stopLoss=leg(1995,'PRIMARY_PEG'))
        self.order(self.m,'buy','.01',1995)
        t=self.order(self.h,'sell','.02',1900)
        self.assertEqual(t['remaining'],'0.01')
        row=self.plan(p['id'])
        self.assertEqual((row['state'],row['order'],row['executionPricing']['quote']),('expired',None,None))
        self.assertIn('只有 0 档',row['executionPricing']['reason'])
        self.assertEqual(self.wallet(self.a,'spot','ETH',field='held'),0)
        self.assertEqual(self.wallet(self.a,'spot','ETH'),2)
        self.check(1,1,0)

    def test_maker_and_triggered_sides_share_one_hold_reduce_fifo_and_keep_both_prices(self):
        self.order(self.m,'sell','.02',2010)
        both=dict(takeProfit=dict(execution='maker',price='2005',**terms('PRIMARY_PEG')),stopLoss=leg(1980))
        p=self.place(**both)
        self.assertEqual((p['makerPricing']['peggedPrice'],p['makerPricing']['submittedPrice'],p['reserved']),('2010','2005','0.04'))
        self.assertEqual(self.wallet(self.a,'spot','ETH',field='held'),D('.04'))
        a=self.plan(p['id'])
        self.assertEqual(a['takeProfit']['reservePrice'],'2010')
        self.assertEqual(self.detail(p['makerId'])['detail']['spotPeg'],p['makerPricing'])
        self.f.cmd(self.a,'reduce_spot_condition',id=p['id'],remaining='.03',expected=a['reductionTerms'])
        self.order(self.m,'buy','.01',1980);self.order(self.m,'buy','.01',1970)
        self.order(self.h,'sell','.01',1980)
        a=self.plan(p['id'])
        self.assertEqual((a['winner'],a['state'],a['executionPricing']['quote']['peggedPrice'],a['order']['remaining']),('stopLoss','working','1970','0.02'))
        self.assertEqual(self.detail(p['makerId'])['detail']['state'],'cancelled')
        self.f.cmd(self.a,'cancel_spot_condition',id=p['id'])
        self.assertEqual((self.wallet(self.a,'spot','ETH',field='held'),self.wallet(self.a,'spot','ETH')),(0,D('1.99')))
        self.check(2,2,2)

    def test_buy_uses_available_difference_and_isolated_margin_cannot_borrow_again_at_trigger(self):
        self.credit(self.admin,120);self.f.cmd(self.admin,'fund_pool',asset='USDT',quantity='120')
        self.move(self.a,'margin:ETH',150)
        credit=dict(wallet='margin',sideEffectType='AUTO_BORROW_REPAY',maxBorrow='51',autoRepayAtCancel=True)
        funded=self.place('buy','.1',stopLoss=leg(2010))
        borrowed=self.place('buy','.1',stopLoss=leg(2010),**credit)
        self.assertEqual((funded['reserved'],borrowed['marginCredit']['borrowed']),('201','51'))
        self.order(self.m,'sell','.01',2010);self.order(self.m,'sell','.3',2030)
        with closing(sqlite3.connect(self.f.db)) as db:
            borrowed_at, = db.execute(
                "SELECT created FROM margin_loan_events WHERE reference=? AND action='borrow'",
                (borrowed['marginCredit']['borrowReference'],),
            ).fetchone()
        # Trigger in a later interest period so repayment covers both interest and principal.
        time.sleep(max(0, borrowed_at + 1 - time.time()))
        self.order(self.h,'buy','.01',2010)
        row=self.plan(funded['id']);miss=self.plan(borrowed['id'])
        self.assertEqual((row['order']['state'],row['executionPricing']['quote']['peggedPrice']),('filled','2030'))
        self.assertEqual((miss['state'],miss['order'],miss['executionPricing']['quote']['peggedPrice']),('expired',None,'2030'))
        self.assertEqual((self.wallet(self.a,'margin:ETH'),self.wallet(self.a,'margin:ETH',field='held')),(150,0))
        with closing(sqlite3.connect(self.f.db)) as db:
            repayments = db.execute("""
                SELECT e.amount, e.principal_part, e.interest_part, e.principal_after
                FROM spot_margin_events s JOIN margin_loan_events e ON e.seq=s.event
                WHERE s.plan=? AND e.action='repay'
            """, (borrowed['id'],)).fetchall()
        self.assertEqual(len(repayments), 1)
        paid, principal, interest, outstanding = repayments[0]
        self.assertEqual((miss['marginCredit']['borrowed'], paid), ('51', 51 * 10**8))
        self.assertGreater(interest, 0)
        self.assertEqual(principal + interest, paid)
        self.assertEqual(outstanding, paid - principal)
        self.assertEqual(D(miss['marginCredit']['openPrincipal']), D(outstanding) / 10**8)
        self.assertEqual(self.wallet(self.a,'spot'),1797)
        self.check(2,2,1)

    def test_pending_peg_maker_activates_at_final_fill_linked_oco_executes_once(self):
        follow=dict(sizing='net',takeProfit=dict(execution='maker',**terms('PRIMARY_PEG')),stopLoss=leg(1900))
        body=ticket(qty='.05',price='1990',followUp=follow)
        nonce=uuid.uuid4().hex
        with second_service(self.f) as peer, ThreadPoolExecutor(5) as pool:
            copies=list(pool.map(lambda i:(peer if i%2 else self.f).cmd(self.a,'spot_peg_list',nonce=nonce,**body),range(5)))
        self.assertTrue(all(x==copies[0] for x in copies))
        parent=copies[0];wid=parent['id']
        self.assertEqual(parent['followUp']['state'],'waiting')
        self.order(self.h,'sell','.02',1990);self.order(self.m,'sell','.02',2050)
        self.assertEqual(self.f.api('/spot/order-lists?id='+wid,self.a)['items'][0]['state'],'waiting')
        self.order(self.h,'sell','.03',1990)
        item=self.f.api('/spot/order-lists?id='+wid,self.a)['items'][0]
        self.assertEqual((item['state'],item['effectiveTake']['reservePrice'],item['takeProfit']['pegPriceType']),('armed','2050','PRIMARY_PEG'))
        a=self.plan(item['plan'])
        self.assertEqual(a['executionPricing']['fill'],item['activationFill']['seq'])
        self.order(self.m,'buy','.01',1900);self.order(self.m,'buy','.07',1890)
        self.order(self.h,'sell','.01',1900)
        out=self.plan(item['plan']);self.assertEqual((out['state'],out['executionPricing']['quote']['peggedPrice']),('filled','1890'))
        self.assertEqual(self.f.api('/orders/requests/receipt',self.a,dict(kind='spot_peg_list',**body),nonce)['item'],parent)
        self.check(2,2,2,1)

    def test_rules_missing_initial_maker_depth_and_rejected_pending_activation(self):
        for rule in (leg(1900,'PRIMARY_PEG',timeInForce='IOC'),leg(1900,offset=101),leg(1900,execution='market'),leg(2100),leg(1900,price='1'),leg(1900,pegOffsetValue=.5)):
            self.place(stopLoss=rule,want=422)
        self.place(takeProfit=dict(execution='maker',**terms('PRIMARY_PEG')),stopLoss=leg(1900),want=422)
        body=dict(type='limit',venue='spot',wallet='spot',symbol='ETH',side='buy',quantity='.04',price='1990',
                  followUp=dict(sizing='net',takeProfit=dict(execution='maker',**terms('PRIMARY_PEG')),stopLoss=leg(1900)))
        p=self.f.cmd(self.a,'spot_peg_list',**body)
        self.order(self.h,'sell','.04',1990)
        item=self.f.api('/spot/order-lists?id='+p['id'],self.a)['items'][0]
        self.assertEqual((item['state'],item['plan']),('rejected',None));self.assertIn('只有 0 档',item['reason'])
        self.assertEqual(self.wallet(self.a,'spot','ETH',field='held'),0)
        self.check(0,0,0,1)

    def test_cannot_discard_or_rewrite_a_snapshot_and_an_old_archive_has_no_evidence(self):
        p=self.place(stopLoss=leg(1990))
        self.order(self.m,'buy','.01',1990);self.order(self.m,'buy','.06',1980);self.order(self.h,'sell','.01',1990)
        self.check(1,1,1)
        with closing(sqlite3.connect(self.f.db)) as db:
            for sql in ('DELETE FROM spot_condition_peg_legs','UPDATE spot_condition_peg_samples SET reason=reason',
                        'INSERT OR REPLACE INTO spot_condition_peg_samples SELECT * FROM spot_condition_peg_samples'):
                with self.assertRaises(sqlite3.IntegrityError):db.execute(sql)
            db.execute("UPDATE commands SET result=json_remove(result,'$.pegLegs') WHERE json_extract(result,'$.id')=?",(p['id'],));db.commit()
        self.assertGreater(self.f.api('/spot/conditions/pegs/audit',self.admin)['mismatches'],0)

    def test_same_print_prices_fok_and_ioc_before_either_child_changes_the_book(self):
        fok=self.place(stopLoss=leg(1990,timeInForce='FOK'))
        ioc=self.place(stopLoss=leg(1990,timeInForce='IOC'))
        self.order(self.m,'buy','.003',1990)
        self.order(self.m,'buy','.015',1980)
        self.order(self.h,'sell','.003',1990)
        all_or_none=self.plan(fok['id'])
        partial=self.plan(ioc['id'])
        self.assertEqual(all_or_none['executionPricing'],partial['executionPricing'])
        self.assertEqual((all_or_none['state'],all_or_none['order']['timeInForce'],all_or_none['order']['filled']),('expired','FOK','0'))
        self.assertEqual((partial['state'],partial['order']['timeInForce'],partial['order']['filled']),('expired','IOC','0.015'))
        self.assertEqual((self.wallet(self.a,'spot','ETH'),self.wallet(self.a,'spot','ETH',field='held')),(D('1.985'),0))
        self.check(2,2,2)

    def test_isolated_explicit_price_is_checked_against_live_mark_even_if_the_selected_level_would_pass(self):
        self.move(self.a,'margin:ETH',150)
        invalid=self.place('buy','.04',wallet='margin',stopLoss=leg(2010,price='2500'),want=422)
        self.assertIn('指定价格',invalid['error'])
        parent=ticket(qty='.01',price='1990',wallet='margin',followUp=dict(sizing='net',stopLoss=leg(1800,price='2500')))
        self.f.cmd(self.a,'spot_peg_list',want=422,**parent)
        self.assertEqual((self.wallet(self.a,'margin:ETH'),self.wallet(self.a,'margin:ETH',field='held')),(150,0))
        p=self.place('buy','.04',wallet='margin',stopLoss=leg(2010,price='2180'))
        self.assertEqual(p['reserved'],'87.2')
        self.f.prices['ETH']=1900
        self.wait_for(lambda: self.f.api('/market?venue=perp&symbol=ETH')['mark']['price']=='1900')
        self.order(self.m,'sell','.003',2010)
        self.order(self.m,'sell','.1',2020)
        self.order(self.h,'buy','.003',2010)
        row=self.plan(p['id'])
        self.assertEqual((row['state'],row['order'],row['executionPricing']['quote']['peggedPrice']),('expired',None,'2020'))
        self.assertIn('指定价格',row['reason'])
        self.assertEqual((self.wallet(self.a,'margin:ETH'),self.wallet(self.a,'margin:ETH',field='held')),(150,0))
        self.check(1,1,0)

    def test_device_rotation_revokes_old_order_and_replay_access_but_keeps_one_order_under_the_owner(self):
        d=new_device()
        nonce=uuid.uuid4().hex
        body=dict(kind='spot_peg_condition',symbol='ETH',side='sell',wallet='spot',quantity='.04',stopLoss=leg(1990))
        ack=self.f.api('/command',self.a,body,nonce)
        self.assertEqual(self.f.api('/login',data=self.credentials,device=d),{'step':'verify_device'})
        proof=self.f.email_proof('device',self.credentials,d)
        fresh=self.f.api('/login',data={**self.credentials,**proof},device=d)['token']
        self.f.api('/command',self.a,body,nonce,want=401)
        self.f.api('/spot/conditions?id='+ack['id'],self.a,want=401)
        self.f.api('/command',fresh,body,nonce,want=401)
        self.assertEqual(self.f.api('/command',fresh,body,nonce,device=d),ack)
        self.order(self.m,'buy','.003',1990)
        self.order(self.m,'buy','.1',1980)
        self.order(self.h,'sell','.003',1990)
        item,=self.f.api('/spot/conditions?id='+ack['id'],fresh,device=d)['items']
        self.assertEqual((item['owner'],item['state'],item['order']['filled']),(self.aid,'filled','0.04'))
        self.check(1,1,1)
