"""Market provenance, archive integrity and consistency with the actual risk mark."""
from fixture import perp_sample
import hashlib
import io
import sqlite3
import time
import unittest
import zipfile
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from datetime import datetime, timezone
from threading import Barrier
from urllib.parse import urlencode

from fixture import Instance

DAY = 86_400_000
MINUTE = 60_000


def utc(day):
    return int(datetime.fromisoformat(day).replace(tzinfo=timezone.utc).timestamp() * 1000)


class MarketFeeds(unittest.TestCase):
    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)

    def query(self, source, interval, *, pair='BTCUSDT', want=200, **options):
        params = dict(source=source, symbol=pair, interval=interval, limit=320, details='true')
        return self.f.api('/klines?' + urlencode({**params, **options}), want=want)

    def file(self, pair, interval, period, key, values, *, corrupt=False, wrong_name=False):
        filename = f'{pair}-{interval}-{key}'
        path = f'/data/futures/um/{period}/markPriceKlines/{pair}/{interval}/{filename}.zip'
        step = {'1m': MINUTE, '15m': 15 * MINUTE, '1h': 60 * MINUTE, '1d': DAY}[interval]
        body = 'open_time,open,high,low,close,volume,close_time\n'
        for t,o,h,l,c,*close in values:
            body += f'{t},{o},{h},{l},{c},0,{close[0] if close else t+step-1}\n'
        data = io.BytesIO()
        with zipfile.ZipFile(data,'w',zipfile.ZIP_DEFLATED) as z:
            z.writestr(('other' if wrong_name else filename) + '.csv', body)
        raw = data.getvalue()
        self.f.archive_files[path] = raw
        checksum = '0'*64 if corrupt else hashlib.sha256(raw).hexdigest()
        self.f.archive_files[path + '.CHECKSUM'] = f'{checksum}  {filename}.zip\n'.encode()
        return path

    def test_optional_trade_activity_uses_reported_turnover_and_directions(self):
        t = utc('2024-02-29')
        def bar(i,volume,quote,n,buy,buy_quote):
            stamp=t+i*MINUTE
            return [stamp,'100','105','95','102',volume,stamp+MINUTE-1,quote,n,buy,buy_quote,'0']
        raw = [bar(0,'10.05000000','1010.12',4,'3.00000001','302.05000001'),
               bar(1,'0.000','0.0',0,'0','0'),bar(2,'0.00000001','0.00002',1,'0.0000000100000001','0.00001'),
               bar(3,'0','0',1,'0','0'),[t+4*MINUTE,'100','105','95','100','1',t+5*MINUTE-1]]
        self.f.chart_overrides['BNBUSDT']=(200,raw)
        opts=dict(pair='BNBUSDT',endTime=t+5*MINUTE)
        plain=self.query('spot','1m',**opts)
        rich=self.query('spot','1m',activity='true',**opts)
        self.assertNotIn('activity',plain)
        self.assertEqual(plain['rows'],rich['rows'])
        self.assertEqual(len(self.f.chart_requests),1)
        self.assertEqual(rich['activity'],{
            str(t):{'trades':'4','quoteVolume':'1010.12','takerBuyVolume':'3.00000001','takerBuyQuoteVolume':'302.05000001'},
            str(t+MINUTE):{'trades':'0','quoteVolume':'0.0','takerBuyVolume':'0','takerBuyQuoteVolume':'0'},
            str(t+2*MINUTE):{'trades':'1','quoteVolume':'0.00002'}})
        self.assertEqual(self.query('spot','1m',details='false',activity='true',**opts),plain['rows'])
        self.assertEqual(self.query('mark','1m',activity='true',**opts)['activity'],{})

    def test_shared_live_page_provenance_and_failure_states(self):
        start=utc('2024-02-29')
        rows = [[start,'101','105','100','102','7',start+MINUTE-1]]
        self.f.chart_overrides['SOLUSDT'] = (200, rows)
        barrier=Barrier(16)
        def read(i):
            barrier.wait()
            return self.query('spot','1m',pair='SOLUSDT',details=str(i%2==0).lower())
        with ThreadPoolExecutor(16) as pool:
            results=list(pool.map(read,range(16)))
        self.assertEqual(len([r for r in self.f.chart_requests if r[1]['symbol']==['SOLUSDT']]),1)
        self.assertEqual(results[0],{'source':'spot','rows':[rows[0][:6]],'asOf':start+MINUTE-1,'status':'delayed'})
        self.assertEqual(results[1],results[0]['rows'])
        history=self.query('mark','1m',pair='SOLUSDT',endTime=start+1)
        self.assertEqual((history['status'],history['rows'][0][5]),('history','0'))
        self.f.chart_overrides['BTCUSDT']=(451,{'msg':'restricted'})
        self.assertIn('地区',self.query('mark','1m',want=451)['error'])
        self.f.chart_overrides['XRPUSDT']=(429,{})
        self.assertIn('限额',self.query('mark','1m',pair='XRPUSDT',want=429)['error'])
        self.f.chart_overrides['BNBUSDT']=(200,[[start,'100','95','90','110','2',start+59999]])
        self.query('spot','1m',pair='BNBUSDT',want=503)
        future=(int(time.time())//60+3)*MINUTE
        self.f.chart_overrides['DOGEUSDT']=(200,[[future,'100','110','99','103','2',future+59999]])
        self.query('spot','1m',pair='DOGEUSDT',want=503)
        self.f.chart_overrides['ADAUSDT']=(200,[[start,'100','110','99','103','2',start+2*DAY]])
        self.query('spot','1m',pair='ADAUSDT',want=503)
        shortened=[1608552000000,'22646.70','22774','21815','22681.32','14924.656327',1608558440521]
        self.f.chart_overrides['ETHUSDT']=(200,[shortened])
        partial=self.query('spot','4h',pair='ETHUSDT',endTime=shortened[0])
        self.assertEqual((partial['asOf'],partial['rows']),(shortened[6],[shortened[:6]]))

    def test_sampled_price_replay_restart_and_stale_risk_gate(self):
        deadline=time.monotonic()+5
        while not (initial:=self.f.api('/market?venue=perp&symbol=BTC')['mark']) and time.monotonic()<deadline:
            time.sleep(.05)
        self.assertTrue(initial['fresh'])
        self.assertEqual(initial['at'],initial['atMs']//1000)
        self.f.stop()
        self.f.mark_times['BTC']=initial['atMs']
        self.f.prices['BTC']=70000
        epoch=utc('2024-02-29')
        with closing(sqlite3.connect(self.f.db)) as db:
            for ms,price in [(2500,102),(2850,97),(51234,120)]:
                perp_sample(db,'BTC',epoch+ms,price*100_000_000)
            db.commit()
        self.f.start()
        time.sleep(.25)
        self.assertEqual(self.f.api('/market?venue=perp&symbol=BTC')['mark'],initial)
        self.assertEqual(self.query('venue-mark','1s',startTime=epoch,endTime=epoch+59999)['rows'],
            [[epoch+2000,'102','102','97','97','0'],[epoch+51000,'120','120','120','120','0']])
        minute=self.query('venue-mark','1m',startTime=epoch,endTime=epoch)
        self.assertEqual((minute['rows'],minute['asOf']),([[epoch,'102','120','97','120','0']],epoch+51234))
        self.assertEqual(self.query('venue-perp','1m',startTime=epoch,endTime=epoch)['rows'],[])
        self.f.stop()
        self.f.mark_times['BTC']=epoch
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute('DELETE FROM mark_samples WHERE symbol=? AND observed_ms>?',('BTC',epoch+59999))
            db.commit()
        self.f.start()
        stale=self.f.api('/market?venue=perp&symbol=BTC')['mark']
        self.assertEqual((stale['fresh'],stale['price'],stale['atMs']),(False,'120',epoch+51234))
        self.assertEqual(self.query('venue-mark','1m')['status'],'delayed')
        token=self.f.signup({'email':'mark_client@customer.test','password':'sample-long-pass'})['token']
        address='39'*20
        self.f.allocate(token,'ERC20',address)
        txid=self.f.transfer_event('ERC20',address,500)
        self.assertEqual(self.f.verify(token,'ERC20',txid)['new'],1)
        self.f.cmd(token,'transfer',asset='USDT',quantity='500',**{'from':'funding','to':'futures'})
        self.f.cmd(token,'order',venue='perp',symbol='BTC',quantity='0.1',price='120',side='buy',type='limit',want=503)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT COUNT(*) FROM orders').fetchone()[0],0)
        self.f.stop()
        self.f.mark_times.clear()
        self.f.start()
        deadline=time.monotonic()+5
        while not self.f.api('/market?venue=perp&symbol=BTC')['mark']['fresh'] and time.monotonic()<deadline:
            time.sleep(.05)
        quote=self.f.api('/market?venue=perp&symbol=BTC')['mark']
        report=self.query('venue-mark','1s')
        self.assertEqual((report['status'], report['asOf'],report['rows'][-1][4]),('live',quote['atMs'],'70000'))
        trade=self.f.cmd(token,'order',venue='perp',symbol='BTC',quantity='0.001',price='70000',side='buy',type='limit')
        self.assertEqual(trade['state'],'open')

    def test_public_archive_digest_paging_and_gaps(self):
        day=utc('2024-02-29')
        values=[(day+i*MINUTE,100+i,105+i,97+i,102+i) for i in (0,1,2,4,5,6)]
        path=self.file('BTCUSDT','1m','daily','2024-02-29',values)
        def query(i):
            return self.query('mark-archive','1m',startTime=day,endTime=day+6*MINUTE,limit=1+i%4)
        with ThreadPoolExecutor(12) as pool:
            pages=list(pool.map(query,range(18)))
        self.assertEqual(self.f.archive_requests.count(path),1)
        self.assertEqual(self.f.archive_requests.count(path+'.CHECKSUM'),1)
        self.assertEqual(pages[2]['asOf'],day+3*MINUTE-1)
        self.assertTrue(all(r['status']=='published' for r in pages))
        grouped=self.query('mark-archive','3m',startTime=day,endTime=day+6*MINUTE)
        self.assertEqual(grouped['rows'],[[day,'100','107','97','104','0']])
        partial=values[:2]+[(*values[2],day+2*MINUTE+17000)]
        self.file('XRPUSDT','1m','daily','2024-02-29',partial)
        incomplete=self.query('mark-archive','1m',pair='XRPUSDT',startTime=day,endTime=day+2*MINUTE)
        self.assertEqual(incomplete['asOf'],partial[-1][-1])
        self.assertEqual(self.query('mark-archive','3m',pair='XRPUSDT',startTime=day,endTime=day)['rows'],[])
        past=self.query('mark-archive','1m',endTime=day+4*MINUTE,limit=2)
        self.assertEqual([r[0] for r in past['rows']],[day+2*MINUTE,day+4*MINUTE])
        for pair,kw in [('ETHUSDT',{'corrupt':True}),('BNBUSDT',{'wrong_name':True})]:
            self.file(pair,'1m','daily','2024-02-29',values,**kw)
            self.query('mark-archive','1m',pair=pair,startTime=day,endTime=day,want=503)
        self.query('mark-archive','1s',want=422)
        self.assertEqual(self.query('mark-archive','1m',pair='DOGEUSDT',startTime=day,endTime=day)['status'],'empty')
        tomorrow=(int(time.time()*1000)//DAY+1)*DAY
        self.assertEqual(self.query('mark-archive','1m',startTime=tomorrow)['rows'],[])

    def test_archived_weeks_cross_files_and_months_must_be_complete(self):
        feb=utc('2024-02-01')
        for key, offset, length in [('2024-02',0,29),('2024-03',29,31)]:
            self.file('ETHUSDT','1d','monthly',key,[(feb+i*DAY,200+i,204+i,199+i,201+i) for i in range(offset,offset+length)])
        month=self.query('mark-archive','1M',pair='ETHUSDT',startTime=feb,endTime=feb)
        self.assertEqual((month['rows'],month['asOf']),([[feb,'200','232','199','229','0']],feb+29*DAY-1))
        monday=utc('2024-02-26')
        week=self.query('mark-archive','1w',pair='ETHUSDT',startTime=monday,endTime=monday)
        self.assertEqual((week['rows'],week['asOf']),([[monday,'225','235','224','232','0']],monday+7*DAY-1))
        self.file('SOLUSDT','1d','monthly','2024-02',[(feb+i*DAY,100,108,98,105) for i in range(29) if i!=8])
        incomplete=self.query('mark-archive','1M',pair='SOLUSDT',startTime=feb,endTime=feb)
        self.assertEqual(incomplete,{'source':'mark-archive','asOf':None,'status':'empty','rows':[]})
