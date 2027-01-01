"""Public prices, chart history and financial commands use each market's own evidence."""
import sqlite3
import time
from contextlib import closing
from urllib.parse import urlencode

from fixture import Instance
from test_platform import PlatformCase


class IndependentReferences(PlatformCase):
    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)

    def market(self, venue):
        return self.f.api('/market?' + urlencode({'venue': venue, 'symbol': 'SOL'}))

    def chart(self, source):
        return self.f.api('/klines?' + urlencode({
            'source': source, 'symbol': 'SOLUSDT', 'interval': '1s', 'details': 'true',
        }))

    def restart(self):
        self.f.stop()
        self.f.start()
        for venue in ('spot', 'perp'):
            self.wait_for(lambda: self.market(venue)['referenceFeed']['status'] != 'waiting')

    def test_distinct_accepted_prices_chart_trigger_and_liquidation_receipt(self):
        self.f.prices['SOL'] = 80
        self.f.perp_prices['SOL'] = 100
        self.f.index_prices['SOL'] = 120
        self.restart()
        spot, perp = self.market('spot'), self.market('perp')
        self.assertIsNone(spot['index'])
        self.assertEqual(spot['mark']['price'], '80')
        self.assertEqual((perp['mark']['price'], perp['index']['price']), ('100','120'))
        self.assertEqual(perp['mark']['atMs'], perp['index']['atMs'])
        for source, price in [('venue-mark','100'), ('venue-index','120'), ('venue-margin-mark','80')]:
            series = self.chart(source)
            self.assertEqual(series['rows'][-1][4], price)
            self.assertEqual(series['reference']['source'], 'spot-ticker' if source == 'venue-margin-mark' else 'usd-m-premium-index')

        long, _, _ = self.user('split-long')
        short, _, _ = self.user('split-short')
        for token in (long, short):
            self.credit(token, 600)
            self.move(token, 'futures', 500)
        for token, side in [(long,'buy'), (short,'sell')]:
            self.order(token, side, '1', 100, sym='SOL', venue='perp', leverage=10)
        rule = self.f.cmd(long, 'perp_conditional', venue='perp', symbol='SOL',
                          workingType='mark', direction='above', triggerPrice='102',
                          type='limit', side='buy', quantity='.1', price='95', leverage=5)
        path = '/perp/conditions?id='+rule['id']
        self.assertEqual(self.f.api(path, long)['items'][0]['state'], 'armed')
        self.assertEqual(self.f.api('/positions/liquidations', short)['items'], [])
        self.f.prices['SOL'] = 150
        self.f.index_prices['SOL'] = 135
        self.restart()
        self.assertEqual(self.market('spot')['mark']['price'], '150')
        self.assertEqual(self.f.api(path, long)['items'][0]['state'], 'armed')
        self.assertEqual(self.f.api('/positions/liquidations', short)['items'], [])
        self.f.perp_prices['SOL'] = 103
        self.restart()
        self.wait_for(lambda: self.f.api(path, long)['items'][0]['state'] != 'armed')
        self.assertEqual(self.f.api(path, long)['items'][0]['observation']['mark']['price'], '103')
        self.f.perp_prices['SOL'] = 115
        self.restart()
        self.wait_for(lambda: self.f.api('/positions/liquidations', short)['items'])
        for receipt in self.f.api('/positions/liquidations', short)['items']:
            self.assertEqual((receipt['mark'], receipt['indexPrice'], receipt['markSource']),
                             ('115','135','usd-m-premium-index'))
        self.f.cli('audit-wallets')

    def test_feed_outages_old_samples_and_conflicting_retransmissions(self):
        # An outage at cold start must never promote a cached spot value to a contract mark.
        self.f.stop()
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute("DELETE FROM mark_samples WHERE symbol='SOL'")
            db.commit()
        self.f.perp_reference_reply = lambda: (451, {'message':'restricted'})
        self.f.start()
        self.wait_for(lambda: self.market('perp')['referenceFeed']['status'] == 'restricted')
        blocked = self.market('perp')
        self.assertEqual((blocked['mark'], blocked['index']), (None, None))
        self.assertTrue(self.market('spot')['mark']['fresh'])
        token, _, _ = self.user('restricted-feed')
        self.credit(token, 300)
        self.move(token, 'futures', 200)
        self.order(token, 'buy', '.1', 107, sym='SOL', venue='perp', want=503)
        self.f.perp_reference_reply = None
        self.f.perp_prices['SOL'] = 107
        self.f.index_prices['SOL'] = 105
        self.f.perp_times['SOL'] = int(time.time()*1000)
        self.f.spot_reference_reply = lambda: (503, {})
        self.restart()
        self.assertEqual(self.market('spot')['referenceFeed']['status'], 'unavailable')
        original = self.market('perp')
        self.assertEqual((original['mark']['price'], original['index']['price']), ('107','105'))
        self.assertEqual(self.order(token, 'buy', '.1', 105, sym='SOL', venue='perp')['state'], 'open')
        self.f.index_prices['SOL'] = 199
        self.restart()
        conflict = self.market('perp')
        self.assertEqual(conflict['referenceFeed']['status'], 'conflict')
        self.assertEqual((conflict['mark'],conflict['index']), (original['mark'], original['index']))
        self.f.perp_times['SOL'] += 900_000
        self.restart()
        self.assertEqual(self.market('perp')['referenceFeed']['status'], 'stale')
        self.assertEqual(self.market('perp')['index']['atMs'], original['index']['atMs'])
        self.f.perp_times['SOL'] = original['mark']['atMs'] - 1000
        self.restart()
        self.assertEqual(self.market('perp')['referenceFeed']['status'], 'out_of_order')
        self.f.spot_reference_reply = None
        self.f.perp_times.clear()
        self.f.index_prices['SOL'] = 106
        self.restart()
        self.assertEqual(self.market('perp')['index']['price'], '106')
        self.assertEqual(self.market('spot')['referenceFeed']['status'], 'ok')
