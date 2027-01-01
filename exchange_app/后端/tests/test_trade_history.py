"""Private account history through matching, ledger delivery, cancellation and close settlement."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import sqlite3
from urllib.parse import urlencode

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service


class TradeHistory(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.aid, _ = self.user('history-owner')
        self.b, self.bid, _ = self.user('history-peer')
        for who in (self.a, self.b):
            self.credit(who, 1000)
            self.move(who, 'spot', 500)
            self.move(who, 'futures', 300)
        self.credit(self.a, 1, native=True)
        self.move(self.a, 'spot', 1, 'ETH')

    def page(self, kind='executions', who=None, want=200, **terms):
        return self.f.api('/orders/' + kind + '?' + urlencode(terms),
                          self.a if who is None else who, want=want)

    def test_partials_cancel_replay_actual_fees_and_date_boundaries(self):
        self.f.cmd(self.admin, 'set_trade_fees', venue='spot', symbol='ETH',
                   makerPpm=500, takerPpm=1000, expected='0')
        oid = self.order(self.a,'sell','.15',2000)['id']
        self.order(self.b,'buy','.02',2000)
        self.order(self.b,'buy','.03',2000)
        filters = dict(account='spot',symbol='ETH',side='sell',order=oid)
        partial = self.page('history',status='partial',**filters)['items']
        self.assertEqual([(r['filled'],r['remaining']) for r in partial], [('0.05','0.1')])
        page = self.page(limit=1,role='maker',**filters)
        newest = page['items'][0]
        self.assertEqual(page['next'],newest['seq']+':sell')
        self.order(self.b,'buy','.01',2000)
        tail = self.page(limit=1,role='maker',before=page['next'],**filters)
        self.assertEqual([r['quantity'] for r in tail['items']],['0.02'])
        self.assertIsNone(tail['next'])
        self.f.cmd(self.a,'cancel_order',id=oid)
        self.assertEqual(self.page('history',status='partial',**filters)['items'],[])
        for state in ('cancelled','has_fill'):
            record = self.page('history',status=state,**filters)['items'][0]
            self.assertEqual([record[k] for k in ('state','filled','remaining','reserve')],
                             ['cancelled','0.06','0.09','0'])
        self.assertEqual(self.wallet(self.a,'spot','ETH'),Decimal('.94'))
        self.assertEqual(self.wallet(self.a,'spot','ETH','held'),0)
        self.assertEqual(self.wallet(self.a,'spot'),Decimal('619.94'))
        items = self.page(role='maker',**filters)['items']
        self.assertEqual([r['commission']['paid'] for r in items],['0.01','0.03','0.02'])
        for row in items:
            received = self.f.api('/orders/receipt?order='+oid+'&fill='+row['seq'],self.a)
            self.assertEqual(received['items'][0], {k:row[k] for k in received['items'][0]})
            self.assertIsNone(row['realizedPnl'])
            self.assertNotIn('uid',row)
            at = row['atMs']//1000
            self.assertIn(row,self.page(startSec=at,endSec=at+1,**filters)['items'])
            self.assertNotIn(row,self.page(endSec=at,**filters)['items'])
        self.assertEqual(self.page(role='taker',**filters)['items'],[])
        self.assertEqual(self.page(who=self.b,order=oid)['items'],[])
        self.assertEqual(self.page('history',who=self.b,order=oid)['items'],[])
        self.assertEqual(self.page('history',who=self.support,order=oid)['items'],[])
        self.page(who='',want=401)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.page(role='maker',**filters)['items'],items)
        self.f.cli('audit-spot-settlements')
        self.f.cli('audit-wallets')

    def test_futures_close_realized_pnl_for_each_side_and_isolated_wallet(self):
        terms=dict(venue='perp',sym='SOL',leverage=5)
        self.order(self.a,'buy','1',100,**terms)
        self.order(self.b,'sell','1',100,**terms)
        lot=self.me(self.a)['contracts'][0]['id']
        close=dict(**terms,intent='close',contract=lot)
        sell=self.order(self.a,'sell','.5',102,**close)['id']
        buy=self.order(self.b,'buy','.5',102,**close)['id']
        for who,oid,role,pnl in ((self.a,sell,'maker','1'),(self.b,buy,'taker','-1')):
            row=self.page(who=who,account='futures',symbol='SOL',role=role,order=oid)['items'][0]
            receipt=self.f.api('/orders/receipt?order='+oid+'&fill='+row['seq'],who)
            self.assertEqual(row['realizedPnl'],receipt['items'][0]['settlement']['realizedPnl'])
            self.assertEqual((row['intent'],row['price'],row['amount'],row['realizedPnl']),('close','102','51',pnl))
        self.move(self.b,'margin:ETH',100)
        self.order(self.a,'sell','.02',2000)
        margin=self.order(self.b,'buy','.02',2000,wallet='margin')['id']
        self.assertEqual(self.page(who=self.b,account='margin')['items'][0]['order'],margin)
        self.assertEqual(self.page(who=self.b,account='spot')['items'],[])
        self.assertEqual(self.page(who=self.b,account='margin',symbol='BTC')['items'],[])
        self.f.cli('audit-perp-closes')

    def test_prevented_quantity_does_not_count_as_executed_and_filters_validate(self):
        self.order(self.a,'sell','.02',2000)
        prevented=self.order(self.a,'buy','.02',2000,selfTradePreventionMode='EXPIRE_TAKER')
        self.assertEqual(prevented['state'],'expired_in_match')
        self.assertEqual(self.page('history',status='has_fill')['items'],[])
        self.assertEqual(self.page('history',status='partial')['items'],[])
        stopped=self.page('history',status='expired_in_match')['items'][0]
        self.assertEqual((stopped['id'],stopped['filled'],stopped['preventedQuantity']),(prevented['id'],'0','0.02'))
        self.assertEqual(self.page()['items'],[])
        for kind,terms in [
            ('executions',dict(before='0:buy')),('executions',dict(before='1:both')),
            ('history',dict(before='1:sell')),('executions',dict(status='open')),
            ('history',dict(role='maker')),('history',dict(status='invalid')),
            ('history',dict(limit=101)),('executions',dict(endSec=1,startSec=1)),
            ('history',dict(symbol='DOGE')),('executions',dict(account='funding')),
            ('history',dict(order=' ')),('executions',dict(side='short'))
        ]:
            self.page(kind,want=422,**terms)

    def test_legacy_fill_precision_role_and_both_legs_across_page_boundary(self):
        sale=self.order(self.a,'sell','.03',2000)['id']
        purchase=self.order(self.b,'buy','.03',2000)['id']
        with closing(sqlite3.connect(self.f.db,timeout=6)) as db:
            seq,side,ms=db.execute('SELECT seq,taker_side,subsecond_ms FROM fills WHERE buy=?',(purchase,)).fetchone()
            try:
                # Historical ownership correction as supported by the account candle projection.
                with db:
                    db.execute('UPDATE orders SET uid=? WHERE id=?',(self.aid,purchase))
                    db.execute('UPDATE fills SET taker_side=NULL,subsecond_ms=NULL WHERE seq=?',(seq,))
                first=self.page(limit=1)
                self.assertEqual(first['next'],str(seq)+':buy')
                other=self.page(limit=1,before=first['next'])
                legs=first['items']+other['items']
                self.assertEqual([(r['order'],r['side']) for r in legs],[(purchase,'buy'),(sale,'sell')])
                self.assertTrue(all(r['precision']=='s' and r['atMs']%1000==0 and r['role'] is None for r in legs))
                self.assertIsNone(other['next'])
                self.assertEqual(self.page(role='maker')['items'],[])
                self.assertEqual(self.page(who=self.b)['items'],[])
            finally:
                with db:
                    db.execute('UPDATE orders SET uid=? WHERE id=?',(self.bid,purchase))
                    db.execute('UPDATE fills SET taker_side=?,subsecond_ms=? WHERE seq=?',(side,ms,seq))

    def test_twenty_row_pages_across_replicas_preserve_before_cursor_and_read_frozen_history(self):
        maker = self.order(self.a, 'sell', '.15', 2000)['id']
        with second_service(self.f) as replica, ThreadPoolExecutor(4) as pool:
            def buy(i):
                server = replica if i % 2 else self.f
                return server.cmd(self.b, 'order', venue='spot', symbol='ETH', side='buy',
                                  type='limit', price='2000', quantity='0.005')['id']
            initial = list(pool.map(buy, range(23)))
            snapshot = self.page(order=maker)
            self.assertEqual(len(snapshot['items']), 20)
            before = snapshot['next']
            newer = list(pool.map(buy, range(4)))
            older = replica.api('/orders/executions?' + urlencode(dict(order=maker, before=before)), self.a)
            self.assertIsNone(older['next'])
            frozen = self.page(limit=100, order=maker)['items']
            self.assertEqual(len(frozen), 27)
            self.assertEqual(snapshot['items'] + older['items'], frozen[4:])
            self.assertEqual({r['order'] for r in self.page(who=self.b, limit=100)['items']}, set(initial+newer))
            self.f.cmd(self.admin, 'user_control', target=self.aid, field='frozen', value=True, reason='核对历史成交')
            self.assertEqual(replica.api('/orders/executions?limit=100&order='+maker,self.a)['items'], frozen)
            state = self.page('history', order=maker, status='cancelled')['items'][0]
            self.assertEqual((state['filled'],state['remaining'],state['reserve']),('0.135','0.015','0'))
        self.assertEqual(self.wallet(self.a,'spot','ETH','held'),0)
        self.assertEqual(self.wallet(self.a,'spot'),770)
        self.f.cli('audit-spot-settlements')
