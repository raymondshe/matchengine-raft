"""Check the market board against the order book, candles and public wire responses."""
from concurrent.futures import ThreadPoolExecutor
import time
import unittest

from fixture import Instance
import test_platform


def quote(symbol, price='2075.01000000'):
    end = int(time.time()*1000)
    return dict(symbol=symbol, openTime=end-86400000, closeTime=end, lastPrice=price, openPrice='2000',
                highPrice='2100', lowPrice='1975', priceChangePercent='3.7505', volume='11.125',
                quoteVolume='22700.12500000', count=4)


class MarketTickers(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.f = Instance().__enter__()
        cls.addClassCleanup(cls.f.__exit__, None, None, None)
        cls.case = test_platform.PlatformCase()
        cls.case.f = cls.f

    def get(self, source, symbols=None, **kwargs):
        query = '/markets/tickers?source='+source
        if symbols is not None:
            query+='&symbols='+','.join(symbols)
        return self.f.api(query, **kwargs)

    def test_native_matching_candles_and_order_receipts(self):
        buyer=self.case.user('行情买方')[0]
        seller=self.case.user('行情卖方')[0]
        self.case.credit(buyer, 600)
        self.case.move(buyer,'spot',300)
        self.case.move(buyer,'futures',300)
        self.case.credit(seller, 300)
        self.case.credit(seller, '0.2', native=True)
        self.case.move(seller,'spot','0.2','ETH')
        self.case.move(seller,'futures',300)
        for price in ['2001.25','2003.75']:
            self.case.order(seller,'sell','.02',price)
            self.case.order(buyer,'buy','.02',price)
        self.case.order(seller,'sell','.02','1999.5',venue='perp',leverage=3)
        self.case.order(buyer,'buy','.02','1999.5',venue='perp',leverage=3)
        proofs={}
        for venue,expected in [('spot',('2','0.04','80.1','2001.25','2003.75')),('perp',('1','0.02','39.99','1999.5','1999.5'))]:
            source='venue-'+venue
            batch=self.get(source)
            self.assertEqual({r['symbol'] for r in batch['rows']},{s+'USDT' for s in self.f.prices})
            self.assertEqual(batch['missing'],[])
            row=next(r for r in batch['rows'] if r['symbol']=='ETHUSDT')
            self.assertEqual(tuple(row[k] for k in ['count','volume','quoteVolume','openPrice','lastPrice']),expected)
            self.assertEqual((row['lowPrice'],row['highPrice']),(expected[3],expected[4]))
            self.assertEqual(row['closeTime']-row['openTime'],86400000)
            self.assertEqual(row['spark'][-1],row['lastPrice'])
            last=row['lastTrade']
            open_time=last['atMs']//60000*60000
            candle=self.f.api(f'/klines?source={source}&symbol=ETHUSDT&interval=1m&startTime={open_time}&endTime={open_time+59999}&limit=1&details=true')['rows'][0]
            self.assertEqual((candle[0],candle[4]),(open_time,row['lastPrice']))
            empty=next(r for r in batch['rows'] if r['symbol']=='BTCUSDT')
            self.assertIsNone(empty['lastPrice'])
            self.assertIsNone(empty.get('lastTrade'))
            self.assertEqual(set(empty['spark']),{None})
            subset=self.get(source,['ETHUSDT'])['rows']
            self.assertEqual([(r['symbol'],r['lastTrade']) for r in subset],[('ETHUSDT',last)])
            proofs[venue]={'symbol':'ETHUSDT','source':source,'interval':'1m','openTime':open_time,'field':'execution','price':row['lastPrice'],'execution':last}
        self.assertNotEqual(proofs['spot']['execution']['seq'],proofs['perp']['execution']['seq'])
        for venue,proof in proofs.items():
            placed=self.case.order(buyer,'buy','.01',proof['price'],venue=venue,chartPrice=proof,**({'leverage':3} if venue=='perp' else {}))
            self.assertEqual(placed['chartPrice'],proof)
            self.assertEqual(self.f.api('/orders/receipt?order='+placed['id'],buyer)['detail']['chartPrice'],proof)

    def test_shared_requests_preserve_decimals_and_partial_chunks(self):
        calls=[]
        def reply(symbols):
            calls.append(symbols)
            if 'ZDOWNUSDT' in symbols: return 503,{}
            return 200,[quote(s) for s in symbols]
        self.f.market_ticker_reply=reply
        symbols=[f'P{i:02}USDT' for i in range(24)]+['ZDOWNUSDT']
        with ThreadPoolExecutor(max_workers=7) as pool:
            batches=list(pool.map(lambda _:self.get('spot',symbols),range(7)))
        self.assertEqual(len(calls),2)
        for b in batches:
            self.assertEqual(b['missing'],sorted(symbols)[20:])
            self.assertEqual(len(b['rows']),20)
            self.assertEqual(b['rows'][0]['lastPrice'],'2075.01000000')

    def test_delisted_fallback_malformed_rows_and_http_errors(self):
        calls=[]
        def reply(symbols):
            calls.append(symbols)
            if symbols is None: return 200,[quote('AAAUSDT'),quote('BADUSDT','9000'),{'symbol':'INVALID'}]
            if 'RATEUSDT' in symbols: return 429,{}
            if 'RESTRICTEDUSDT' in symbols: return 451,{}
            return 400,{'code':-1121}
        self.f.market_ticker_reply=reply
        for missing in ['MISSINGUSDT','GONEUSDT']:
            batch=self.get('spot',['AAAUSDT','BADUSDT',missing])
            self.assertEqual([r['symbol'] for r in batch['rows']],['AAAUSDT'])
            self.assertEqual(batch['missing'],sorted(['BADUSDT',missing]))
        self.assertEqual(calls.count(None),1)
        for token,status in [('RATEUSDT',429),('RESTRICTEDUSDT',451)]:
            self.get('spot',[token],want=status)
        self.assertEqual(calls.count(None),1)
        self.get('venue-spot',['DOGEUSDT'],want=422)
        self.get('mark',['BTCUSDT'],want=422)
        self.get('spot',['ethusdt'],want=422)

    def test_public_tape_source_time_and_proof_order(self):
        at=int(time.time()*1000)-100
        self.f.alert_trades['TESTUSDT']=[
            dict(a=9007199254740993,T=at,p='11.0100',q='0.2',m=False),
            dict(a=9007199254740994,T=at,p='11.0101',q='0.1',m=True)]
        data=self.f.api('/markets/trades?source=spot&symbol=TESTUSDT')
        self.assertEqual(data['rows'],[[at,'11.0101','0.1',True,'9007199254740994'],[at,'11.0100','0.2',False,'9007199254740993']])
        self.assertEqual(self.f.api('/markets/trades?source=spot&symbol=TESTUSDT'),data)
        self.f.alert_trades['BADTAPEUSDT']=[dict(a=8,T=at,p='12',q='0.1',m=True)]*2
        self.f.api('/markets/trades?source=spot&symbol=BADTAPEUSDT',want=503)
        self.f.api('/markets/trades?source=venue-perp&symbol=TESTUSDT',want=422)
