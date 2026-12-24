"""Eight-hour funding uses the site's own depth, isolated collateral, and both sides of the ledger."""
from fixture import perp_sample, perp_samples
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode

from fixture import Instance
from test_platform import PlatformCase

S = 10**8
WINDOW = 28_800_000
STEP = 5_000
SLOTS = WINDOW // STEP
REQUIRED = SLOTS * 9 // 10

def clock():
    return time.time_ns() // 1_000_000

def prepare_window(db, symbol, end, premiums, mark, *, late=False, omit_mark=False):
    """Replay archived inputs in the disposable fixture. Production only samples a live book."""
    index = mark * S
    rows = []
    weight_sum = weighted_sum = 0
    start = end - WINDOW
    last = SLOTS - (20 if late else 0)
    for weight, p in enumerate(premiums, last-len(premiums)+1):
        bid = index + index*max(0,p)//S - (1 if p<=0 else 0)
        ask = index + index*min(0,p)//S + (1 if p>=0 else 0)
        if p>0: ask=bid+1
        if p<0: bid=ask-1
        slot=start+(weight-1)*STEP
        rows.append((symbol, slot, index, bid, ask, p, slot+5, slot-(89_000 if omit_mark else 100)))
        weight_sum += weight
        weighted_sum += weight*p
    perp_samples(db,[(r[0],r[7],r[2],r[2]) for r in rows])
    db.executemany('INSERT INTO perp_funding_observations VALUES(?,?,?,?,?,?,?,?)', rows)
    last_good = rows[-1][1] if rows else 0
    db.execute("""UPDATE perp_funding_windows SET ends_ms=?,last_slot=?,last_good=?,samples=?,weights=?,weighted=?,
        quality=?,bid=?,ask=?,index_price=? WHERE symbol=?""",
        (end,last_good,last_good,len(rows),weight_sum,weighted_sum,'sampled' if rows else 'waiting',
         rows[-1][3] if rows else None,rows[-1][4] if rows else None,index,symbol))
    if not omit_mark:
        perp_sample(db,symbol,end-100,index)

class PerpetualFunding(PlatformCase):
    sandbox=True

    @classmethod
    def setUpClass(cls):
        # Independent calendars keep settling one scenario from charging another test's lots.
        pass

    def setUp(self):
        self.f=Instance(sandbox=True).__enter__()
        self.addCleanup(self.f.__exit__,None,None,None)
        self.admin=self.f.api('/login',data=self.f.staff['平台管理员'])['token']
        self.support=self.f.api('/login',data=self.f.staff['客服坐席'])['token']

    def funded(self,label,amount):
        t,uid,_=self.user(label)
        self.f.cmd(t,'sandbox_fund')
        if amount: self.move(t,'futures',amount)
        return t,uid

    def pair(self,l,s,qty='.01',long_lev=10,short_lev=10):
        self.order(l,'buy',qty,'60000',venue='perp',sym='BTC',leverage=long_lev)
        fill=self.order(s,'sell',qty,'60000',venue='perp',sym='BTC',leverage=short_lev)
        self.assertEqual(fill['state'],'filled')
        return self.f.api('/positions/history?state=open',l)['items'][0]['id']

    def bills(self,t,want=200,**params):
        return self.f.api('/funding/payments?'+urlencode(params),t,want=want)

    def prime(self,cids,premiums,mark=60000,*,symbol='BTC',late=False,omit_mark=False,end=None,fail=False):
        end=end or clock()//WINDOW*WINDOW
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute('BEGIN IMMEDIATE')
            for cid in cids:
                db.execute('UPDATE contracts SET created=? WHERE id=?',((end-WINDOW)//1000,cid))
            prepare_window(db,symbol,end,premiums,mark,late=late,omit_mark=omit_mark)
            if fail:
                db.execute("""CREATE TRIGGER funding_fixture_fail BEFORE INSERT ON movements WHEN NEW.reason='永续资金费收入'
                    BEGIN SELECT RAISE(ABORT,'funding rollback fixture'); END""")
        return end

    def settled(self,symbol='BTC'):
        self.wait_for(lambda:self.f.api('/funding/periods?symbol='+symbol)['items'],12)
        return self.f.api('/funding/periods?symbol='+symbol)['items'][0]

    def test_real_depth_uses_fractional_impact_weight_and_excludes_unsupported_quotes(self):
        a,_=self.funded('bid',950);b,_=self.funded('ask',950)
        top=self.order(a,'buy','.4','2020',venue='perp',leverage=10)['id']
        self.order(a,'buy','.8','2010',venue='perp',leverage=10)
        ask=self.order(b,'sell','1.2','2030',venue='perp',leverage=10)['id']
        path='/funding?symbol=ETH'
        self.wait_for(lambda:self.f.api(path)['quality']=='sampled',12)
        quote=self.f.api(path)
        target=2000*S*S
        bid=target*2010*S//(40_000_000*2010*S+target-40_000_000*2020*S)
        self.assertEqual(int(Decimal(quote['bid'])*S),bid)
        self.assertEqual((quote['ask'],quote['index'],quote['slots'],quote['required']),('2030','2000',5760,5184))
        p=(bid-2000*S)*S//(2000*S)
        self.assertEqual(Decimal(quote['premiumPercent']),Decimal(p)/10**6)
        self.assertEqual(Decimal(quote['ratePercent']),Decimal(min(750000,p-50000))/10**6)
        obs=self.f.api('/funding/observations?'+urlencode(dict(symbol='ETH',end=quote['endsMs'])))
        self.assertTrue(obs['items'])
        self.assertEqual(obs['items'][0]['bid'],quote['bid'])
        self.f.cmd(a,'cancel_order',id=top)
        self.f.cmd(b,'cancel_order',id=ask)
        self.wait_for(lambda:self.f.api(path)['quality']=='depth',12)
        self.assertIsNone(self.f.api(path)['ratePercent'])
        obs=self.f.api('/funding/observations?'+urlencode(dict(symbol='ETH',end=quote['endsMs'])))
        self.f.stop();self.f.start()
        self.assertEqual(self.f.api('/funding/observations?'+urlencode(dict(symbol='ETH',end=quote['endsMs'])))['items'],obs['items'])
        self.f.api('/funding?symbol=DOGE',want=422)
        self.f.api('/funding/periods?symbol=ETH&limit=101',want=422)
        self.bills('',want=401)

    def test_only_boundary_exposure_pays_once_two_sided_receipts_and_privacy(self):
        a,aid=self.funded('long',200);b,bid=self.funded('short',200)
        lot=self.pair(a,b,qty='.02')
        # An earlier partial close removes exactly its size from the boundary notional.
        for t,side in [(a,'sell'),(b,'buy')]:
            self.order(t,side,'.005','60000',venue='perp',sym='BTC',intent='close',contract=lot)
        closed=self.pair(a,b,qty='.001')
        for t,side in [(a,'sell'),(b,'buy')]:
            self.order(t,side,'.001','60000',venue='perp',sym='BTC',intent='close',contract=closed)
        end=self.prime([lot,closed],[0]*SLOTS)
        # Receipts and transfers arriving together all see the same committed boundary.
        nonce=str(uuid.uuid4())
        def transfer(_):
            return self.f.cmd(a,'transfer',asset='USDT',quantity='1',nonce=nonce,**{'from':'futures','to':'spot'})
        with ThreadPoolExecutor(8) as pool: list(pool.map(transfer,range(10)))
        period=self.settled()
        self.assertEqual((period['state'],period['endsMs'],period['ratePercent'],period['contracts'],period['paid']),('settled',end,'0.01',1,'0.09'))
        long=self.bills(a)['items'][0];short=self.bills(b)['items'][0]
        self.assertEqual((long['ref'],long['quantity'],long['income'],long['fromFree'],long['fromMargin'],long['side']),(short['ref'],'0.015','-0.09','0.09','0','long'))
        self.assertEqual((short['income'],short['side'],short['direction']),('0.09','short','receive'))
        self.assertNotIn('payer',short);self.assertNotIn('fromFree',short);self.assertNotIn('payee',long)
        self.assertEqual(self.wallet(a,'futures'),Decimal('108.91'))
        self.assertEqual(self.wallet(b,'futures'),Decimal('110.09'))
        foreign,_=self.funded('stranger',0)
        self.assertEqual(self.bills(foreign,contract=lot)['items'],[])
        self.bills(self.support,scope='platform',want=403);self.bills(a,scope='platform',want=403)
        staff=self.bills(self.admin,scope='platform',contract=lot)['items'][0]
        self.assertEqual((staff['payer'],staff['payee'],staff['ref']),(aid,bid,long['ref']))
        future=self.pair(a,b,qty='.001')
        self.assertEqual(self.bills(a,contract=future)['items'],[])
        self.f.stop();self.f.start()
        self.assertEqual(self.bills(a)['items'],[long])
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT uid,free_delta,held_delta FROM movements WHERE ref=? ORDER BY seq',(long['ref'],)).fetchall(),
                [(aid,-9_000_000,0),(bid,9_000_000,0)])
            self.assertFalse(db.execute('PRAGMA foreign_key_check').fetchall())

    def test_negative_fee_uses_only_payers_free_and_own_isolated_margin(self):
        a,_=self.funded('receiver',200);b,_=self.funded('payer','122')
        lot=self.pair(a,b,qty='.02')
        self.prime([lot],[-1_000_000]*REQUIRED)
        period=self.settled()
        self.assertEqual((period['ratePercent'],period['paid'],period['shortfall']),('-0.75','9','0'))
        pay=self.bills(b)['items'][0]
        self.assertEqual((pay['income'],pay['fromFree'],pay['fromMargin'],pay['side']),('-9','2','7','short'))
        self.assertEqual(self.wallet(b,'futures',field='held'),113)
        p=self.f.api('/positions/pnl',b)
        self.assertEqual((p['totals']['fundingOut'],p['totals']['pnl'],p['totals']['closing']),('9','-9','113'))
        receipt=self.f.api('/positions/pnl/entries?'+urlencode(dict(asset='USDT',zone=p['zone'],day=p['end'],snapshot=p['days'][-1]['snapshot'],category='funding')),b)['items'][0]
        self.assertEqual((receipt['amount'],receipt['freeDelta'],receipt['heldDelta'],receipt['symbol']),('-9','-2','-7','BTC'))
        self.assertEqual(self.f.api('/positions/pnl',a)['totals']['fundingIn'],'9')
        self.assertEqual(self.wallet(a,'futures'),89)
        pos=self.f.api('/positions/risk?symbol=BTCUSDT&selected='+lot,b)['selected']
        self.assertEqual(pos['id'],lot)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT long_margin,short_margin FROM contracts WHERE id=?',(lot,)).fetchone(),(120*S,113*S))

    def test_margin_shortfall_recorded_without_crediting_uncollected_money(self):
        a,_=self.funded('long',800);b,_=self.funded('short',60)
        lot=self.pair(a,b,long_lev=1)
        self.f.prices['BTC']=54000
        with closing(sqlite3.connect(self.f.db)) as db,db:
            perp_sample(db,'BTC',clock(),54000*S)
        proposal=self.f.api('/positions/margin?'+urlencode(dict(contract=lot,direction='remove',amount='57')),b)['proposal']
        self.f.cmd(b,'position_margin',contract=lot,direction='remove',amount='57',quote=proposal['quote'])
        self.move(b,'funding',57,source='futures')
        self.prime([lot],[-1_000_000]*SLOTS,mark=54000)
        self.settled()
        pay=self.bills(b)['items'][0];get=self.bills(a)['items'][0]
        self.assertEqual((pay['expected'],pay['fromMargin'],pay['income'],pay['shortfall'],get['income']),('4.05','3','-3','1.05','3'))
        self.assertEqual(self.wallet(a,'futures'),203)
        self.assertEqual(self.f.api('/positions/pnl',b)['totals']['fundingOut'],'3')
        self.assertEqual(self.f.api('/positions/pnl',a)['totals']['fundingIn'],'3')
        self.assertEqual(self.wallet(b,'futures',field='held'),0)

    def test_fee_crossing_maintenance_settles_and_cancels_reduce_only(self):
        a,_=self.funded('thin-long',60);b,_=self.funded('backed-short',800)
        lot=self.pair(a,b,short_lev=1)
        pending=self.order(a,'sell','.001','62400',venue='perp',sym='BTC',intent='close',contract=lot)['id']
        self.prime([lot],[1_000_000]*SLOTS,mark=54400)
        self.settled()
        p=self.bills(a)['items'][0]
        self.assertEqual((p['expected'],p['fromMargin'],p['income']),('4.08','4.08','-4.08'))
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT state,exit FROM contracts WHERE id=?',(lot,)).fetchone(),('liquidated',54400*S))
            self.assertEqual(db.execute('SELECT state FROM orders WHERE id=?',(pending,)).fetchone(),('cancelled',))
        self.assertEqual(self.wallet(a,'futures',field='held'),0)
        self.assertEqual(self.wallet(b,'futures',field='held'),0)

    def test_replaying_old_funding_only_liquidates_collateral_debited_in_that_window(self):
        a,_=self.funded('historical-thin',66);b,_=self.funded('historical-peer',800)
        x,_=self.funded('new-long',200);y,_=self.funded('new-short',200)
        old=self.pair(a,b,short_lev=1)
        self.order(x,'buy','.01',61000,venue='perp',sym='BTC',leverage=10)
        self.order(y,'sell','.01',61000,venue='perp',sym='BTC',leverage=10)
        new=self.f.api('/positions/history?state=open',x)['items'][0]['id']
        bid=self.order(a,'buy','.001',60000,venue='perp',sym='BTC',leverage=10)['id']
        self.prime([old],[1_000_000]*SLOTS,mark=54400)
        self.settled()
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT state FROM contracts WHERE id=?',(new,)).fetchone(),('open',))
            self.assertEqual(db.execute('SELECT state FROM orders WHERE id=?',(bid,)).fetchone(),('open',))
            self.assertEqual(db.execute('SELECT route,mark FROM perp_liquidations WHERE contract=?',(old,)).fetchone(),('paired',54400*S))
            self.assertEqual(db.execute('SELECT COUNT(*) FROM perp_liquidations WHERE contract=?',(new,)).fetchone()[0],0)
        self.assertEqual(self.wallet(a,'futures',field='held'),6)
        self.f.cli('audit-insurance')

    def test_gap_stale_end_and_missing_mark_publish_reasons_without_charges(self):
        a,_=self.funded('gap-long',100);b,_=self.funded('gap-short',100)
        lot=self.pair(a,b)
        end=clock()//WINDOW*WINDOW-2*WINDOW
        self.prime([lot],[0]*(REQUIRED-1),end=end)
        self.prime([],[-2]*REQUIRED,symbol='ETH',end=end,mark=2000,late=True)
        self.prime([],[0]*SLOTS,symbol='SOL',end=end,mark=80,omit_mark=True)
        for sym,state in [('BTC','coverage'),('ETH','closing_depth'),('SOL','mark')]:
            r=self.settled(sym)
            self.assertEqual((r['state'],r['endsMs'],r['throughMs']),('offline',end+WINDOW,end+2*WINDOW))
            h=self.f.api('/funding/periods?symbol='+sym+'&limit=1')
            old=self.f.api('/funding/periods?symbol='+sym+'&before='+h['next'])['items'][0]
            self.assertEqual((old['state'],old['paid'],old['ratePercent']),(state,'0',None))
        self.assertEqual(self.bills(a)['items'],[])
        self.assertEqual(self.wallet(b,'futures'),40)

    def test_interrupted_settlement_rolls_back_both_wallets_then_retries_once(self):
        a,_=self.funded('atomic-a',150);b,_=self.funded('atomic-b',150)
        lot=self.pair(a,b)
        self.prime([lot],[0]*SLOTS,fail=True)
        self.f.cmd(a,'transfer',asset='USDT',quantity='1',**{'from':'futures','to':'spot'},want=500)
        self.assertEqual(self.wallet(a,'futures'),90);self.assertEqual(self.wallet(b,'futures'),90)
        self.assertEqual(self.bills(a)['items'],[])
        self.assertEqual(self.f.api('/funding/periods?symbol=BTC')['items'],[])
        # An unrelated C2C/customer operation can still commit.
        self.f.cmd(a,'ticket',subject='资金费查询',body='请核对该期账单。')
        with closing(sqlite3.connect(self.f.db)) as db,db: db.execute('DROP TRIGGER funding_fixture_fail')
        self.move(a,'spot',1,source='futures')
        self.assertEqual(self.settled()['paid'],'0.06')
        self.assertEqual(len(self.bills(a)['items']),1)

    def test_hedged_account_uses_starting_free_and_can_trace_every_running_balance(self):
        a,aid=self.funded('both-sides',120);b,_=self.funded('pays-first',200);c,_=self.funded('receives-last',200)
        received=self.pair(b,a)
        paid=self.pair(a,c)
        self.prime([received,paid],[0]*SLOTS)
        self.assertEqual(self.settled()['paid'],'0.12')
        page=self.bills(a,limit=1)
        outgoing=page['items'][0]
        incoming=self.bills(a,before=page['next'])['items'][0]
        self.assertEqual((incoming['contract'],incoming['income'],outgoing['contract'],outgoing['income']),(received,'0.06',paid,'-0.06'))
        self.assertEqual((outgoing['fromFree'],outgoing['fromMargin']),('0','0.06'))
        with closing(sqlite3.connect(self.f.db)) as db:
            for uid, in db.execute("SELECT DISTINCT uid FROM wallets WHERE wallet='futures'"):
                f=h=0
                for df,dh,fa,ha in db.execute("SELECT free_delta,held_delta,free_after,held_after FROM movements WHERE uid=? AND wallet='futures' ORDER BY seq",(uid,)):
                    f+=df;h+=dh
                    self.assertEqual((fa,ha),(f,h))
                self.assertEqual(db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='futures'",(uid,)).fetchone(),(f,h))
            self.assertEqual(db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='futures'",(aid,)).fetchone(),(6_000_000,120*S-6_000_000))

    def test_zero_rate_records_participation_without_posting_wallet_movements(self):
        a,_=self.funded('zero-long',60);b,_=self.funded('zero-short',60)
        lot=self.pair(a,b)
        self.prime([lot],[-50_000]*SLOTS)
        self.assertEqual(self.settled()['ratePercent'],'0')
        self.assertEqual((self.bills(a)['items'][0]['direction'],self.bills(b)['items'][0]['income']),('flat','0'))
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT COUNT(*) FROM movements WHERE ref LIKE 'PF-%'").fetchone()[0],0)

    def test_pre_upgrade_collateral_baseline_survives_funding(self):
        a,_=self.funded('old-long',60);b,_=self.funded('old-short',60)
        lot=self.pair(a,b)
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DELETE FROM position_margin_terms WHERE contract_id=?',(lot,))
        self.prime([lot],[0]*SLOTS)
        self.settled()
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT long_floor,short_floor FROM position_margin_terms WHERE contract_id=?",(lot,)).fetchone(),(60*S,60*S))
            self.assertEqual(db.execute("SELECT long_margin FROM contracts WHERE id=?",(lot,)).fetchone()[0],60*S-6_000_000)

    def test_read_only_audit_recomputes_period_and_identifies_offsets_and_orphan_movements(self):
        a,_=self.funded('audit-long',60);b,_=self.funded('audit-short',70)
        lot=self.pair(a,b)
        self.prime([lot],[0]*SLOTS)
        period=self.settled()
        path='/funding/reconciliation?period='+period['seq']
        self.f.api(path,want=401);self.f.api(path,a,want=403);self.f.api(path,self.support,want=403)
        report=self.f.api(path,self.admin)
        self.assertEqual((report['mismatches'],report['samples'],report['receipts'],report['movements'],report['paid']),(0,SLOTS,1,2,'0.06'))
        self.f.cli('audit-funding')
        ref=self.bills(a)['items'][0]['ref']
        with closing(sqlite3.connect(self.f.db)) as db,db:
            # Counterbalancing changes still sum to zero but no longer agree with the signed receipt and wallet.
            db.execute("UPDATE movements SET held_delta=held_delta-1 WHERE ref=? AND reason='永续资金费支出'",(ref,))
            db.execute("UPDATE movements SET free_delta=free_delta+1 WHERE ref=? AND reason='永续资金费收入'",(ref,))
            db.execute("UPDATE perp_funding_periods SET paid='99' WHERE seq=?",(period['seq'],))
            db.execute("UPDATE perp_funding_observations SET premium=premium+1 WHERE symbol='BTC' AND slot_ms=(SELECT min(slot_ms) FROM perp_funding_observations WHERE symbol='BTC')")
            db.execute("""INSERT INTO movements(ref,uid,wallet,asset,free_delta,held_delta,free_after,held_after,reason,created)
                SELECT ?,uid,wallet,asset,0,0,free_after,held_after,'永续资金费收入',created FROM movements WHERE ref=? AND reason='永续资金费收入' """,
                ('PF-'+period['seq']+'-unmatched',ref))
        detected=self.f.api(path,self.admin)
        issues={s['issue'] for s in detected['issues']}
        self.assertTrue({'采样溢价不符','周期收付合计与逐笔账单不符','收支流水金额或双方账户不符','流水前后余额不连续','存在无对应账单的资金费流水'}<=issues)
        import subprocess
        from fixture import BIN
        result=subprocess.run([BIN,'audit-funding'],env=self.f.env,capture_output=True,text=True)
        self.assertNotEqual(result.returncode,0)
        self.assertIn('"unmatchedMovements":1',result.stdout)
        # Return the deliberately altered fixture journal to its original state before the global ledger assertion.
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("DELETE FROM movements WHERE ref=?",('PF-'+period['seq']+'-unmatched',))
            db.execute("UPDATE movements SET held_delta=held_delta+1 WHERE ref=? AND reason='永续资金费支出'",(ref,))
            db.execute("UPDATE movements SET free_delta=free_delta-1 WHERE ref=? AND reason='永续资金费收入'",(ref,))
            db.execute("UPDATE perp_funding_periods SET paid='0.06' WHERE seq=?",(period['seq'],))
            db.execute("UPDATE perp_funding_observations SET premium=premium-1 WHERE symbol='BTC' AND slot_ms=(SELECT min(slot_ms) FROM perp_funding_observations WHERE symbol='BTC')")
        self.assertEqual(self.f.api(path,self.admin)['mismatches'],0)


    def test_a_late_upstream_observation_cannot_reprice_or_invalidate_an_already_committed_period(self):
        a,_=self.funded('late-long',100);b,_=self.funded('late-short',100)
        lot=self.pair(a,b)
        self.f.stop()
        self.f.prices.pop('BTC')
        end=clock()//WINDOW*WINDOW
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("DELETE FROM mark_samples WHERE symbol='BTC' AND observed_ms>=?",(end,))
        self.prime([lot],[0]*SLOTS,end=end)
        self.f.start()
        period=self.settled()
        digest=self.bills(a)['items']
        with closing(sqlite3.connect(self.f.db)) as db,db:
            self.assertEqual(db.execute("SELECT mark_watermark FROM perp_funding_periods WHERE seq=?",(period['seq'],)).fetchone(),(end-100,))
            perp_sample(db,'BTC',end-40,60123*S)
        self.assertEqual(self.f.api('/funding/reconciliation?period='+period['seq'],self.admin)['mismatches'],0)
        self.assertEqual(self.bills(a)['items'],digest)
        self.assertEqual(self.f.api('/funding/periods?symbol=BTC')['items'][0]['mark'],'60000')
