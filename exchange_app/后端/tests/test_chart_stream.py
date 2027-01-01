"""End-to-end, read-only WebSocket subscribers and a deterministic upstream market feed."""
import base64
import hashlib
import io
import json
import os
import queue
import select
import socket
import sqlite3
import struct
import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlencode, urlsplit

from test_platform import PlatformCase


def accept_key(key):
    return base64.b64encode(hashlib.sha1((key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()).decode()


class ChartSocket:
    """The fixture consumes ordinary server text frames. It has no application write path."""
    def __init__(self, base, source='venue-spot', frame='1d', symbol='ETHUSDT', depth=False, *, path=None):
        url = urlsplit(base)
        self.conn = socket.create_connection((url.hostname,url.port),timeout=6)
        self.file = self.conn.makefile('rb')
        key = base64.b64encode(os.urandom(16)).decode()
        route,params = ('depth',{}) if depth else ('klines',{'interval':frame})
        path = path or '/api/'+route+'/stream?' + urlencode(dict(source=source,symbol=symbol,**params))
        self.conn.sendall((f'GET {path} HTTP/1.1\r\nHost: {url.netloc}\r\nUpgrade: websocket\r\n'
                           f'Connection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n\r\n').encode())
        try:
            status = self.file.readline().split()
            assert status[1] == b'101', status
            headers = {}
            while (line := self.file.readline().rstrip(b'\r\n')):
                name, value = line.decode().split(':',1)
                headers[name.lower()] = value.strip()
            assert headers['sec-websocket-accept'] == accept_key(key)
        except BaseException:
            self.close()
            raise

    def close(self):
        self.file.close()
        self.conn.close()

    def next(self, event=None):
        while True:
            head = self.file.read(2)
            if not head: raise EOFError('chart socket closed')
            opcode, size = head[0] & 15, head[1] & 127
            if size == 126: size = int.from_bytes(self.file.read(2),'big')
            elif size == 127: size = int.from_bytes(self.file.read(8),'big')
            if size > 1_000_000: raise ValueError('chart frame too large')
            body = self.file.read(size)
            if opcode == 8: raise EOFError('normal close')
            if opcode != 1: continue
            msg = json.loads(body)
            if event is None or msg['event'] == event: return msg


class SubscriberFrames(unittest.TestCase):
    def test_frames_with_exactly_127_payload_bytes_leave_the_next_message_intact(self):
        prefix = b'{"event":"ready","padding":"'
        data = prefix + b'x' * (127 - len(prefix) - 2) + b'"}'
        after = b'{"event":"update"}'
        sock = ChartSocket.__new__(ChartSocket)
        sock.file = io.BytesIO(b'\x81\x7e\x00\x7f' + data + bytes([129, len(after)]) + after)
        self.assertEqual(sock.next()['event'], 'ready')
        self.assertEqual(sock.next()['event'], 'update')


class SpotFixture(BaseHTTPRequestHandler):
    def log_message(self,*args):
        pass

    def do_GET(self):
        if self.path != '/ws/ethusdt@kline_1s':
            self.send_error(404)
            return
        self.protocol_version = 'HTTP/1.1'
        self.send_response(101)
        self.send_header('Upgrade','websocket')
        self.send_header('Connection','Upgrade')
        self.send_header('Sec-WebSocket-Accept',accept_key(self.headers['Sec-WebSocket-Key']))
        self.end_headers()
        self.server.opens += 1
        try:
            while True:
                event = self.server.events.get(timeout=9)
                if event is None: return
                body = json.dumps(event).encode()
                header = bytes((129,len(body))) if len(body)<126 else bytes((129,126))+struct.pack('>H',len(body))
                self.wfile.write(header+body)
                self.wfile.flush()
        except (OSError,queue.Empty):
            pass
        finally:
            self.close_connection = True


class ChartStreams(PlatformCase):
    def test_committed_executions_fanout_reconnect_corrections_and_mark(self):
        seller,_,_ = self.user('streammaker')
        buyer,_,_ = self.user('streambuyer')
        self.credit(seller,1,native=True)
        self.credit(buyer,1000)
        self.move(seller,'spot',1,'ETH')
        self.move(buyer,'spot',1000)
        canonical = '/klines?source=venue-spot&symbol=ETHUSDT&interval=1d&details=true&activity=true'
        with ExitStack() as stack:
            def subscribe(**opts):
                return stack.enter_context(closing(ChartSocket(self.f.base,**opts)))
            with ThreadPoolExecutor(max_workers=16) as workers:
                sockets=list(workers.map(lambda _: ChartSocket(self.f.base),range(64)))
            for ws in sockets: stack.callback(ws.close)
            snapshots=[s.next('snapshot') for s in sockets]
            self.assertTrue(all(m == snapshots[0] for m in snapshots))
            self.assertEqual(snapshots[0]['rows'],[])
            self.order(seller,'sell','.05','1999.99')
            self.order(buyer,'buy','5','1999.99',want=422)
            self.assertFalse(select.select([sockets[0].conn],[],[],.15)[0])
            self.order(buyer,'buy','.02','1999.99',nonce='stream-idempotency-one')
            batch=[s.next('update') for s in sockets]
            self.assertTrue(all(m == batch[0] for m in batch))
            self.assertEqual(batch[0]['transport'],'ledger')
            self.assertEqual(batch[0]['rows'],self.f.api(canonical)['rows'])
            self.assertEqual(batch[0]['revision'],snapshots[0]['revision']+1)
            self.order(buyer,'buy','.02','1999.99',nonce='stream-idempotency-one')
            self.order(buyer,'buy','.03','1999.99')
            change=sockets[0].next('update')
            self.assertEqual(change['activity'],self.f.api(canonical)['activity'])
            self.assertEqual(next(iter(change['activity'].values())),dict(trades='2',quoteVolume='99.9995',
                takerBuyVolume='0.05',takerBuyQuoteVolume='99.9995'))
            late=subscribe()
            self.assertEqual(late.next('snapshot')['rows'],change['rows'])
            # Rollback is invisible, historical corrections beneath the last sequence are republished.
            with closing(sqlite3.connect(self.f.db)) as db:
                db.execute('UPDATE fills SET created=created-86400 WHERE seq=(SELECT MIN(seq) FROM fills)')
                db.rollback()
                db.execute('UPDATE fills SET created=created-86400 WHERE seq=(SELECT MIN(seq) FROM fills)')
                db.commit()
            corrected=sockets[0].next('snapshot')
            self.assertEqual(corrected['rows'],self.f.api(canonical)['rows'])
            self.assertEqual(len(corrected['rows']),2)
            mark=subscribe(source='venue-mark',frame='1M')
            first=mark.next('snapshot')
            newer=int(time.time()*1000)+5
            self.f.prices['ETH']=2001
            self.f.mark_times['ETH']=newer
            mark.conn.settimeout(16)
            update=mark.next('update')
            self.assertEqual(update['rows'][-1][4],'2001')
            self.assertEqual(update['asOf'],newer)
            self.assertEqual(update['rows'],self.f.api('/klines?source=venue-mark&symbol=ETHUSDT&interval=1M'))
            self.assertGreater(update['asOf'],first['asOf'])
            self.assertEqual(update['activity'],{})
        with closing(ChartSocket(self.f.base)) as resumed:
            self.assertEqual(resumed.next('snapshot')['activity'],self.f.api(canonical)['activity'])

    def test_perpetual_execution_recovers_after_server_restart(self):
        short,_,_=self.user('streamshort')
        long,_,_=self.user('streamlong')
        for token in (short,long):
            self.credit(token,100)
            self.move(token,'futures',100)
        order=dict(venue='perp',sym='BTC',leverage=5)
        args=(self.f.base,'venue-perp','1w','BTCUSDT')
        with closing(ChartSocket(*args)) as ws:
            self.assertEqual(ws.next('snapshot')['rows'],[])
            self.order(short,'sell','.002',60000,**order)
            self.order(long,'buy','.001',60000,**order)
            before=ws.next('update')
            self.f.stop()
            self.f.start()
            with self.assertRaises((EOFError,ConnectionResetError)): ws.next()
        with closing(ChartSocket(*args)) as restored:
            snapshot=restored.next('snapshot')
            self.assertEqual(snapshot['rows'],before['rows'])
            self.assertEqual(snapshot['activity'],before['activity'])
            self.order(long,'buy','.001',60000,**order)
            after=restored.next('update')
            canonical=self.f.api('/klines?source=venue-perp&symbol=BTCUSDT&interval=1w&details=true&activity=true')
            self.assertEqual(after['rows'],canonical['rows'])
            self.assertEqual(after['activity'],canonical['activity'])
            self.assertEqual(next(iter(after['activity'].values()))['quoteVolume'],'120')

    def test_public_upstream_socket_shared_reconciles_rollover_and_recovers_to_http(self):
        remote=ThreadingHTTPServer(('127.0.0.1',0),SpotFixture)
        remote.events=queue.Queue()
        remote.opens=0
        threading.Thread(target=remote.serve_forever,daemon=True).start()
        self.f.stop()
        self.f.env['SPOT_STREAM_ORIGIN']=f'ws://127.0.0.1:{remote.server_port}'
        self.f.start()
        start=(int(time.time())-12)*1000
        def row(t,n):
            return [t,'10','10','10','10',str(n),t+999,str(n*10),n,str(n),str(n*10)]
        def tick(t,n,event,done=False):
            r=row(t,n)
            return dict(e='kline',E=event,s='ETHUSDT',k=dict(t=t,T=r[6],s='ETHUSDT',i='1s',o='10',h='10',l='10',c='10',v=r[5],q=r[7],n=n,V=r[9],Q=r[10],x=done))
        self.f.chart_overrides['ETHUSDT']=(200,[row(start,1)])
        requests=len(self.f.chart_requests)
        try:
            with ExitStack() as stack:
                subscribers=[stack.enter_context(closing(ChartSocket(self.f.base,'spot','1s'))) for _ in range(24)]
                snapshots=[s.next('snapshot') for s in subscribers]
                self.assertTrue(all(m==snapshots[0] for m in snapshots))
                self.assertEqual((remote.opens,len(self.f.chart_requests)-requests),(1,1))
                self.assertEqual(snapshots[0]['transport'],'exchange-ws')
                ws=subscribers[0]
                first=tick(start,3,start+999,True)
                remote.events.put(first)
                changed=ws.next('update')
                self.assertEqual(changed['rows'],[row(start,3)[:6]])
                remote.events.put(first)
                remote.events.put(tick(start,1,start+1000,True))
                remote.events.put(tick(start+1000,2,start+1800))
                second=ws.next('update')
                self.assertEqual(second['revision'],changed['revision']+1)
                self.assertEqual(second['rows'],[row(start+1000,2)[:6]])
                self.assertEqual(len(self.f.chart_requests)-requests,1)
                # One unobserved close and a missing second are reconciled from canonical REST.
                canonical=[row(start+1000,1),row(start+2000,4),row(start+3000,2)]
                self.f.chart_overrides['ETHUSDT']=(200,canonical)
                remote.events.put(tick(start+3000,2,start+3800))
                repaired=ws.next('update')
                self.assertEqual(repaired['rows'],[r[:6] for r in canonical])
                self.assertEqual(repaired['activity'][str(start+1000)]['trades'],'1')
                remote.events.put(None)
                self.f.chart_overrides['ETHUSDT']=(200,[row(start,3),*canonical])
                fallback=ws.next('snapshot')
                self.assertEqual(fallback['transport'],'upstream-http')
                self.assertEqual(fallback['rows'],[r[:6] for r in [row(start,3),*canonical]])
            time.sleep(.15)
            stopped=len(self.f.chart_requests)
            time.sleep(1.1)
            self.assertEqual(len(self.f.chart_requests),stopped)
        finally:
            self.f.chart_overrides.pop('ETHUSDT',None)
            remote.events.put(None)
            remote.shutdown()
            remote.server_close()
            self.f.stop()
            self.f.env.pop('SPOT_STREAM_ORIGIN',None)
            self.f.start()


class ExecutionClocks(PlatformCase):
    def test_fill_clock_across_detailed_history_stream_tape_market_and_old_database(self):
        seller,_,_=self.user('clockmaker')
        buyer,_,_=self.user('clockbuyer')
        self.credit(seller,1,native=True)
        self.credit(buyer,2000)
        self.move(seller,'spot',1,'ETH')
        self.move(buyer,'spot',2000)
        for i in range(8):
            self.order(seller,'sell','.01',1990+i)
        with closing(ChartSocket(self.f.base,frame='1d')) as ws:
            self.assertEqual(ws.next('snapshot')['rows'],[])
            before=time.time_ns()//1_000_000
            self.assertEqual(self.order(buyer,'buy','.08',1997)['state'],'filled')
            after=time.time_ns()//1_000_000
            pushed=ws.next('update')
        with closing(sqlite3.connect(self.f.db)) as db:
            records=db.execute('SELECT seq,created,subsecond_ms FROM fills ORDER BY seq').fetchall()
        self.assertEqual(len(records),8)
        precise=[secs*1000+fraction for _,secs,fraction in records]
        self.assertTrue(all(before<=t<=after for t in precise))
        self.assertEqual((pushed['asOf'],pushed['asOfPrecision']),(precise[-1],'ms'))
        day=records[-1][1]//86400*86400*1000
        def page(frame,opened,extra=''):
            return self.f.api(f'/klines/trades?source=venue-spot&symbol=ETHUSDT&interval={frame}&openTime={opened}'+extra)
        live_tape=page('1d',day)
        self.assertEqual([r['time'] for r in live_tape['rows']],[t for t in reversed(precise) if t>=day])
        self.assertTrue(all(r['timePrecision']=='ms' for r in live_tape['rows']))
        market=self.f.api('/market?venue=spot&symbol=ETH')['fills']
        self.assertEqual([r['executedAtMs'] for r in market],precise[::-1])
        self.assertEqual([r['created'] for r in market],[t//1000 for t in precise[::-1]])
        # A clock fixture makes exact-zero, unknown subsecond, ties and UTC month rollover deterministic.
        feb=1709251199
        times=[(feb,None),(feb,0),(feb,7),(feb,499),(feb,999),(feb,999),(feb+1,0),(feb+1,78)]
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.executemany('UPDATE fills SET created=?,subsecond_ms=? WHERE seq=?',
                           [(t,ms,row[0]) for (t,ms),row in zip(times,records)])
        first=page('1s',feb*1000,'&limit=3')
        saved=first['nextCursor']
        last=page('1s',feb*1000,'&limit=3&cursor='+saved)
        stitched=first['rows']+last['rows']
        self.assertEqual([int(r['seq']) for r in stitched],[row[0] for row in records[5::-1]])
        self.assertEqual([r['time']-feb*1000 for r in stitched],[999,999,499,7,0,0])
        self.assertEqual([r.get('timePrecision','s') for r in stitched],['ms']*5+['s'])
        for frame,opened in [('1s',feb),('1m',feb-59),('1d',feb-86399),('1M',1706745600)]:
            detail=self.f.api(f'/klines?source=venue-spot&symbol=ETHUSDT&interval={frame}&startTime={opened*1000}&endTime={opened*1000}&details=true')
            self.assertEqual(detail['rows'],[[opened*1000,'1990','1995','1990','1995','0.06']])
            self.assertEqual((detail['asOf'],detail['asOfPrecision']),(feb*1000+999,'ms'))
        self.f.stop()
        try:
            # The v2 tables and materialized bars survive an upgrade from a seconds-only ledger.
            with closing(sqlite3.connect(self.f.db)) as db,db:
                # Execution-linked orders appeared after the millisecond column.
                self.assertEqual(db.execute('SELECT count(*) FROM order_chart_executions').fetchone(), (0,))
                triggers = db.execute("SELECT name FROM sqlite_schema WHERE type='trigger' AND name GLOB 'chart_execution_*'").fetchall()
                for (name,) in triggers:
                    db.execute('DROP TRIGGER "'+name+'"')
                db.execute('DROP TABLE order_chart_executions')
                # Both products postdate millisecond fills. Reconstruct the entire
                # legacy layout, never leave a partially stripped protection ledger.
                for name in ('pnl_targets','disconnect_guards'):
                    self.assertEqual(db.execute(f'SELECT COUNT(*) FROM {name}').fetchone(), (0,))
                for (name,) in db.execute("SELECT name FROM sqlite_schema WHERE type='trigger' AND (name GLOB 'pnl_*' OR name GLOB 'dg_*')").fetchall():
                    db.execute('DROP TRIGGER "'+name+'"')
                for name in ('pnl_ticks','pnl_watch','pnl_scopes','pnl_targets','disconnect_results','disconnect_orders','disconnect_guards'):
                    db.execute(f'DROP TABLE {name}')
                db.execute('ALTER TABLE fills DROP COLUMN subsecond_ms')
        finally:
            self.f.start()
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN ('pnl_tick_trade','dg_block_late','chart_execution_verify')").fetchone(),(3,))
        again=page('1s',feb*1000,'&limit=3&cursor='+saved)
        self.assertEqual([row['seq'] for row in again['rows']],[row['seq'] for row in last['rows']])
        self.assertTrue(all(r['time']==feb*1000 and 'timePrecision' not in r for r in again['rows']))
        with closing(ChartSocket(self.f.base,frame='1s')) as ws:
            old=ws.next('snapshot')
            self.assertEqual((old['asOf'],old['asOfPrecision']),((feb+1)*1000,'s'))
            self.order(seller,'sell','.01',2000)
            self.order(buyer,'buy','.01',2000)
            fresh=ws.next('update')
            self.assertEqual(fresh['asOfPrecision'],'ms')
            self.assertEqual(fresh['asOf'],self.f.api('/market?venue=spot&symbol=ETH')['fills'][0]['executedAtMs'])
