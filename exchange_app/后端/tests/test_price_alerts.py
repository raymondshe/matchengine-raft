import time

from test_platform import PlatformCase


class PriceAlerts(PlatformCase):
    def add(self, t, condition, value, *, source='venue-spot', frequency='once', symbol='ETHUSDT'):
        return self.f.cmd(t,'price_alert',source=source,symbol=symbol,interval='1m',condition=condition,value=str(value),frequency=frequency)

    def events(self,t):
        return self.f.api('/price-alerts/events',t)['items']

    def test_local_crossings_ignore_unfilled_orders_and_survive_restart(self):
        owner=self.user('local-alert')[0];peer=self.user('alert-book')[0];stranger=self.user('alert-other')[0]
        self.credit(owner,3000);self.move(owner,'spot',3000)
        self.credit(peer,1,native=True);self.move(peer,'spot',1,asset='ETH')
        def trade(price):
            self.order(peer,'sell','.01',price)
            self.order(owner,'buy','.01',price)
        trade(2000)
        rule=self.add(owner,'change_up','1',frequency='repeat')
        self.assertEqual((rule['target'],rule['basePrice']),('2020','2000'))
        daily=self.add(owner,'above',2020,frequency='daily')
        self.order(owner,'buy','.1',2020,timeInForce='FOK')
        self.assertEqual(self.events(owner),[])
        trade(2020);trade(2010);trade(2030)
        self.wait_for(lambda:len(self.events(owner))==3)
        first=self.events(owner);self.assertEqual({r['price'] for r in first},{'2020','2030'})
        self.assertEqual(sum(r['id']==daily['id'] for r in first),1)
        self.assertTrue(self.me(owner)['alertUnread'])
        self.f.api('/price-alerts/event?seq='+first[0]['seq'],stranger,want=422)
        self.f.cmd(stranger,'read_price_alert',seq=first[0]['seq'],want=422)
        self.f.cmd(owner,'read_price_alert',seq=first[0]['seq'])
        self.f.cmd(owner,'read_price_alerts',through=first[1]['seq'])
        self.assertFalse(self.me(owner)['alertUnread'])
        self.f.stop();self.f.start()
        trade(2010);trade(2040)
        self.wait_for(lambda:len(self.events(owner))==4)
        self.assertEqual(self.events(owner)[0]['id'],rule['id'])
        self.f.cmd(owner,'cancel_price_alert',id=rule['id'])
        self.f.cmd(owner,'cancel_price_alert',id=daily['id'])
        self.assertEqual(self.f.api('/price-alerts?state=active',owner)['items'],[])

    def test_public_aggregate_sequence_gap_and_quote_sources(self):
        owner=self.user('agg-alert')[0];sym='BTCUSDT'
        entry=lambda i,p:{'a':i,'p':str(p),'T':int(time.time()*1000)}
        self.f.alert_trades[sym]=[entry(12,60100)]
        self.add(owner,'below',60000,source='spot',symbol=sym)
        self.f.alert_trades[sym].append(entry(14,59800))
        self.wait_for(lambda:any(v==('trades',sym,['13']) for v in self.f.alert_calls))
        self.assertEqual(self.events(owner),[])
        self.f.alert_trades[sym].insert(1,entry(13,59950))
        self.wait_for(lambda:len(self.events(owner))==1)
        r=self.events(owner)[0]
        self.assertEqual((r['source'],r['price'],r['cursor']),('spot','59950','13'))
        self.assertEqual(self.f.api('/price-alerts?state=history',owner)['items'][0]['state'],'fired')
        self.assertEqual(self.events(owner)[0]['seq'],r['seq'])
