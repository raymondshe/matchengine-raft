"""Exercise actual exchange journals on fresh disposable ledgers."""
import calendar
import sqlite3
from contextlib import closing
from decimal import Decimal as D
from urllib.parse import urlencode
from test_c2c_express import ExpressCase


ROOT='/positions/pnl'


class FuturesPnl(ExpressCase):
    sandbox=True

    def setUp(self):
        super().setUp()
        self.a,self.uid,self.creds=self.user('calendar')
        self.b,self.other,_=self.user('hedge')
        for t in [self.a,self.b]:
            self.f.cmd(t,'sandbox_fund')
            self.f.cmd(t,'sandbox_trade_assets')
        self.wait_for(lambda:all((self.f.api('/market?venue='+v+'&symbol='+s)['mark'] or {}).get('fresh')
                                 for s,v in [('SOL','perp'),('BNB','spot')]))

    def trade(self,entry=100,exit=103,size='1'):
        args=dict(venue='perp',sym='SOL',leverage=10)
        self.order(self.a,'buy',size,entry,**args)
        self.order(self.b,'sell',size,entry,**args)
        lot=self.f.api('/positions/risk?symbol=SOLUSDT',self.a)['selected']['id']
        self.order(self.b,'buy',size,exit,**args,intent='close',contract=lot)
        return self.order(self.a,'sell',size,exit,**args,intent='close',contract=lot)['id']

    def fund(self):
        for token in [self.a,self.b]:
            self.move(token,'futures',200)
        self.f.cmd(self.admin,'set_trade_fees',venue='perp',symbol='SOL',makerPpm=200,takerPpm=500,expected='0')

    def report(self,t=None,want=200,**opts):
        return self.f.api(ROOT+'?'+urlencode(opts),self.a if t is None else t,want=want)

    def rows(self,r,t=None,want=200,**extra):
        d=r['days'][-1]
        opts=dict(day=d['day'],zone=r['zone'],asset=r['asset'],snapshot=d['snapshot'])
        return self.f.api(ROOT+'/entries?'+urlencode({**opts,**extra}),self.a if t is None else t,want=want)

    def test_actual_close_net_of_fee_and_margin_separation(self):
        self.fund()
        order=self.trade()
        self.move(self.a,'spot',100,source='futures')
        r=self.report(period='7d')
        t=r['totals']
        self.assertEqual((t['opening'],t['closing'],t['netTransfer'],t['held']),('0','102.9285','100','0'))
        self.assertEqual((t['settled'],t['commission'],t['pnl'],t['returnPct']),('3','0.0715','2.9285','1.46425'))
        self.assertEqual(D(t['closing']),self.wallet(self.a,'futures'))
        self.assertEqual((r['profitDays'],r['lossDays'],r['activeDays'],r['flatDays']),(1,0,1,6))
        self.assertEqual((r['days'][-1]['cumulative'],t['incomeCount'],t['transferCount']),('2.9285',3,2))
        # Closing releases the profit that was just credited to held margin as well.
        self.assertEqual(D(t['released'])-D(t['reserved']),D(t['settled']))
        self.assertGreater(D(t['reserved']),0)
        self.assertNotIn(self.other,str(r))
        receipts=self.rows(r,category='settlement')['items']
        self.assertEqual([(v['order'],v['amount'],v['symbol']) for v in receipts],[(order,'3','SOL')])
        self.assertTrue(all(x['amount']=='0' for x in self.rows(r,category='margin')['items']))
        self.assertEqual(len(self.rows(r,category='all')['items']),5+t['marginCount'])
        inverse=self.report(self.b)
        self.assertEqual(inverse['totals']['settled'],'-3')
        self.assertEqual(inverse['lossDays'],1)
        self.assertEqual(D(inverse['totals']['closing']),self.wallet(self.b,'futures'))

    def test_scope_frozen_reader_owner_and_admin_snapshots(self):
        self.fund()
        self.trade(exit=99)
        self.report('',401)
        self.f.api(ROOT+'/entries','',want=401)
        for t in [self.b,self.support,self.admin]:self.report(t,403,uid=self.uid)
        for t in [self.support,self.b]:self.report(t,403,scope='platform',uid=self.uid)
        self.report(self.admin,422,scope='platform',uid='no-such-user')
        self.f.cmd(self.admin,'user_control',field='frozen',target=self.uid,value=True,reason='账户核查')
        a=self.report()
        adm=dict(scope='platform',uid=self.uid)
        b=self.report(self.admin,**adm)
        self.assertEqual((b['owner'],a['totals']),(self.uid,b['totals']))
        self.assertEqual(self.rows(a)['items'],self.rows(b,self.admin,**adm)['items'])
        self.rows(a,self.admin,422,**adm)
        self.rows(a,self.b,422)
        self.rows(a,self.support,403,**adm)
        self.rows(a,want=422,asset='BNB')
        self.rows(a,want=422,zone='UTC')
        self.rows(a,want=422,day='2000-01-01')
        self.rows(a,want=422,before='0')
        self.rows(a,want=422,snapshot='1.0')
        self.f.cmd(self.admin,'user_control',field='banned',target=self.uid,value=True,reason='登录核查')
        self.report(want=401)
        self.rows(a,want=401)

    def test_calendar_validation_empty_days_and_leap_year(self):
        r=self.report(start='2024-02-28',end='2024-03-01')
        self.assertEqual([d['day'] for d in r['days']],['2024-02-28','2024-02-29','2024-03-01'])
        self.assertIsNone(r['totals']['returnPct'])
        self.assertTrue(all(d['pnl']=='0' and d['snapshot'] is None for d in r['days']))
        for k in [7,30,90]: self.assertEqual(len(self.report(period=str(k)+'d')['days']),k)
        for x in [dict(zone='UTC8'),dict(asset='BTC'),dict(period='1d'),dict(end='2024-01-01'),
                  dict(start='2024-01-01',end='2024-05-01'),dict(start='2024-01-01',end='2023-12-31'),
                  dict(start='2023-02-29',end='2023-03-01'),dict(start='2049-12-01',end='2049-12-31'),
                  dict(start='2024-01-01',end='2024-01-01',period='7d'),dict(owner=self.uid)]:
            self.report(want=422,**x)

    def test_timezone_opening_and_historical_end_boundary(self):
        self.fund()
        self.trade()
        self.move(self.a,'spot',40,source='futures')
        midnight=calendar.timegm((2024,2,29,16,0,0))
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute("""UPDATE movements SET created=CASE reason WHEN '账户划入' THEN ? WHEN '账户划出' THEN ? ELSE ? END
                          WHERE uid=? AND wallet='futures'""",(midnight-1,midnight+86400,midnight,self.uid))
        r=self.report(start='2024-02-29',end='2024-03-01')
        self.assertEqual([d['pnl'] for d in r['days']],['0','2.9285'])
        self.assertEqual(r['days'][1]['opening'],'200')
        self.assertEqual(r['totals']['closing'],'202.9285')
        self.assertEqual(len(self.rows(r)['items']),3)
        s=self.report(start='2024-02-29',end='2024-03-01',zone='UTC')
        self.assertEqual([d['pnl'] for d in s['days']],['2.9285','0'])
        self.assertEqual(s['days'][-1]['outflow'],'40')
        self.assertEqual(s['totals']['closing'],'162.9285')
        s=self.report(start='2024-03-01',end='2024-03-01')
        self.assertEqual((s['totals']['opening'],s['totals']['inflow']),('200','0'))
        self.assertEqual(self.report()['totals']['opening'],'162.9285')

    def test_paging_while_new_movements_arrive_no_duplicates(self):
        self.fund()
        self.trade()
        r=self.report()
        expected=self.rows(r)['items']
        page=self.rows(r,limit=1)
        self.trade(exit=98)
        rows=page['items']
        while page['next']:
            page=self.rows(r,limit=1,before=page['next'])
            rows+=page['items']
        self.assertEqual(rows,expected)
        self.assertEqual(len(rows),4)
        self.assertGreater(len(self.rows(self.report())['items']),len(rows))
        self.assertEqual(len(self.rows(r,category='income')['items']),3)
        for opts in [dict(limit=0),dict(limit=51),dict(category='anything'),dict(before='-1')]:
            self.rows(r,want=422,**opts)

    def test_bnb_fee_actual_currency_only(self):
        self.fund()
        self.move(self.a,'futures','.05','BNB')
        self.f.cmd(self.a,'set_perp_bnb_fee',enabled=True,expected='0')
        self.trade()
        usd=self.report()['totals']
        bnb=self.report(asset='BNB')
        b=bnb['totals']
        self.assertEqual((usd['commission'],usd['pnl'],b['inflow']),('0','3','0.05'))
        self.assertEqual(D(b['closing']),self.wallet(self.a,'futures','BNB'))
        self.assertEqual(D(b['commission']),D('.05')-D(b['closing']))
        self.assertEqual(D(b['pnl']),-D(b['commission']))
        self.assertTrue(D(b['pnl'])<0)
        rows=self.rows(bnb,category='commission')['items']
        self.assertEqual(len(rows),2)
        self.assertTrue(all(v['symbol']=='SOL' and v['order'] for v in rows))
        self.assertEqual(sum(D(x['amount']) for x in rows),D(b['pnl']))

    def test_support_for_one_owned_entry_no_other_positions_or_balances(self):
        self.fund()
        self.trade()
        r=self.report()
        row=self.rows(r,category='settlement')['items'][0]
        ref=dict(type='futures_income',id=row['seq'])
        for kind in ['transfer','margin']:
            self.f.api('/tickets/receipt',self.a,dict(ref,id=self.rows(r,category=kind)['items'][0]['seq']),want=422)
        self.f.cmd(self.b,'ticket',receipt=ref,body='查询别人的流水',want=422)
        self.f.api('/tickets/receipt',self.a,dict(ref,id='0'+row['seq']),want=422)
        tid=self.f.cmd(self.a,'ticket',receipt=ref,body='核对该笔结算')['id']
        path='/tickets/'+tid+'/messages'
        self.assertIsNone(self.f.api(path,self.support)['caseReceipt'])
        self.f.cmd(self.support,'claim_ticket',id=tid)
        card=self.f.api(path,self.support)['caseReceipt']['current']
        for k in ['amount','reason','created','category','ref']:self.assertEqual(card[k],row[k])
        self.assertEqual(set(card),{'amount','reason','created','category','ref','wallet','asset','state'})
        path='/tickets/records?type=futures_income'
        self.assertEqual(len(self.f.api(path,self.a)['items']),3)
        self.assertEqual(self.f.api(path+'&reference='+ref['id'],self.a)['items'][0]['key'],ref)
        self.assertEqual(self.f.api(path+'&reference='+ref['id'],self.b)['items'],[])
        self.f.cli('audit-support')

    def test_inconsistent_journal_or_wallet_fails_closed(self):
        self.fund()
        with closing(sqlite3.connect(self.f.db)) as db:
            for stmt in ["UPDATE movements SET reason='未知入账'","UPDATE movements SET held_after=1","UPDATE wallets SET free=free-1"]:
                with db:db.execute(stmt+" WHERE uid=? AND wallet='futures'",(self.uid,))
                failed=self.report(want=409)
                self.assertNotIn('totals',failed)
                with db:
                    db.execute("UPDATE movements SET reason='账户划入',held_after=0 WHERE uid=? AND wallet='futures'",(self.uid,))
                    db.execute("UPDATE wallets SET free=20000000000 WHERE uid=? AND wallet='futures'",(self.uid,))
                self.assertEqual(self.report()['totals']['closing'],'200')
