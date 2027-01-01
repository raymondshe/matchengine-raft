"""Private isolated-margin calls, two service processes, notification delivery and device binding."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from email import policy
from email.parser import BytesParser
import json
import secrets
import sqlite3
import subprocess
import time
import uuid

from fixture import BIN
from test_account_stream import PrivateSocket, SNAPSHOT
from test_c2c_incoming import second_service
from test_isolated_markets import IsolatedMarketCase
from test_ledger_recovery import command

FEED=SNAPSHOT+'&riskStream=1&c2cStream=1'


class MarginCalls(IsolatedMarketCase):
    def long(self):
        self.fund(1300)
        self.credit(self.owner,1,native=True)
        self.move(self.owner,'margin:ETH',1,'ETH')
        self.f.cmd(self.owner,'borrow',symbol='ETH',asset='USDT',quantity='1000')
        self.move(self.owner,'funding',1000,source='margin:ETH')

    def notices(self,token=None,suffix=''):
        return self.f.api('/margin/calls'+suffix,token or self.owner)['items']

    def at(self,price):
        self.f.prices['ETH']=price
        self.wait_for(lambda:self.f.api('/margin/risk?symbol=ETH',self.owner)['account']['markPrice']==str(price))

    def options(self,percent=155,hours=4,rev='0',**kw):
        return self.f.cmd(self.owner,'margin_call_settings',symbol='ETH',thresholdPercent=percent,repeatHours=hours,expectedRevision=rev,**kw)

    def tearDown(self):
        report=self.f.api('/margin/calls/audit',self.admin)
        self.assertEqual(report['mismatches'],0,report)
        super().tearDown()

    def test_custom_threshold_is_separate_from_collateral_and_changes_are_device_bound(self):
        self.long()
        self.move(self.owner,'spot',400)
        nonce=uuid.uuid4().hex
        with second_service(self.f) as peer:
            def update(f):
                return f.cmd(self.owner,'margin_call_settings',symbol='ETH',thresholdPercent=155,repeatHours=4,expectedRevision='0',nonce=nonce)
            with ThreadPoolExecutor(4) as pool: returned=list(pool.map(update,[self.f,peer]*2))
            self.assertTrue(all(r==returned[0] for r in returned))
            self.at(1450)
            self.wait_for(lambda:len(self.notices())==1)
        rule=returned[0]['callSettings']
        self.assertEqual((rule['thresholdPercent'],rule['repeatHours'],rule['revision']),(155,4,'1'))
        self.assertEqual(rule['nextChangeMs']-rule['changedMs'],3600000)
        self.options(160,1,want=409)
        self.options(160,1,'1',want=409)
        for ratio,hours in [(110,4),(201,4),(1.22,4),(125,2),(True,12)]:self.options(ratio,hours,'1',want=422)
        self.options(150,4,'1',amount='1000',want=422)
        self.f.api('/command',self.owner,dict(kind='margin_call_settings',symbol='ETH',thresholdPercent=140,repeatHours=1,expectedRevision='1'),uuid.uuid4().hex,401,device='1'*64)
        a=self.f.api('/margin/risk?symbol=ETH',self.owner)['account']
        self.assertFalse(a['autoTopUp']['enabled']);self.assertEqual(a['risk']['callPercent'],122)
        self.assertGreater(Decimal(a['noticeBoundary']['price']),Decimal(a['risk']['call']['price']))
        event=self.notices()[0]
        self.assertEqual((event['markPrice'],event['severity'],event['ruleRevision']),('1450','call','1'))
        self.assertEqual(self.wallet(self.owner,'spot'),400)
        self.assertFalse(self.notices(self.book))
        self.assertFalse(self.notices(suffix='?symbol=BTC'))
        self.f.api('/margin/calls?id='+event['id'],self.book,want=404)
        self.f.api('/margin/calls?before='+event['seq'],self.book,want=422)
        self.f.api('/margin/calls?scope=platform',self.support,want=403)
        self.f.api('/margin/calls/audit',self.owner,want=403)

    def test_offline_historical_calls_escalate_and_rearm_after_recovery(self):
        self.long();self.at(1200)
        self.wait_for(lambda:bool(self.notices()) and self.notices()[0]['mail']['state']=='sent')
        first=self.notices()[0]
        self.assertEqual((first['severity'],first['thresholdPercent'],first['repeatHours'],first['read']),('call',122,24,False))
        self.assertTrue(self.me(self.owner)['marginCallUnread'])
        self.assertEqual(first['mail']['transport'],'local-mailbox')
        letter=BytesParser(policy=policy.default).parsebytes((self.f.path/'mailbox'/(first['id']+'.eml')).read_bytes())
        self.assertEqual(letter['Subject'], 'Isolated margin risk alert')
        self.assertIn('ETH/USDT',letter.get_content())
        self.assertNotIn(self.uid,letter.get_content())
        self.assertNotIn('1200',letter.get_content())
        self.at(1080)
        self.wait_for(lambda:len(self.notices())==2)
        critical=self.notices()[0]
        self.assertEqual((critical['cycle'],critical['severity']),(first['cycle'],'liquidation'))
        self.f.stop();self.f.start()
        time.sleep(9);self.assertEqual(len(self.notices()),2)
        self.at(1650)
        self.wait_for(lambda:self.notices()[0]['outcome']=='recovered')
        self.at(1200);self.wait_for(lambda:len(self.notices())==3)
        third=self.notices()[0];self.assertNotEqual(third['cycle'],first['cycle'])
        self.f.cmd(self.owner,'read_margin_call',id=critical['id'],through=True)
        page=self.f.api('/margin/calls?limit=1',self.owner)
        self.assertTrue(page['unread']);self.assertFalse(page['items'][0]['read'])
        older=self.notices(suffix='?before='+page['next'])
        self.assertEqual([r['id'] for r in older],[critical['id'],first['id']]);self.assertTrue(all(r['read'] for r in older))
        self.f.cmd(self.owner,'read_margin_call',id=third['id'],through=False)
        self.assertFalse(self.me(self.owner)['marginCallUnread'])
        self.move(self.owner,'margin:ETH',1002)
        self.f.cmd(self.owner,'repay',symbol='ETH',asset='USDT',repayAll=True)
        self.assertEqual(self.notices()[0]['outcome'],'repaid')

    def test_account_stream_negotiation_unread_and_revocation_on_new_device(self):
        self.owner,self.uid,credentials=self.user('call-stream')
        self.long();baseline=self.f.api(FEED,self.owner)['accountStream']['cursor']
        self.assertNotIn('risk',self.f.api(SNAPSHOT,self.owner)['accountStream']['cursor'])
        self.assertEqual(baseline['risk'],'0')
        with second_service(self.f) as peer,closing(PrivateSocket(peer)) as ws:
            self.assertEqual(ws.subscribe(ws.proof(self.f,self.owner),baseline)['event'],'ready')
            self.f.prices['ETH']=1200
            self.wait_for(lambda:bool(self.notices()))
            msg=ws.next('update')
            self.assertTrue(msg['marginCallUnread']);self.assertEqual(msg['from'],baseline)
            self.assertEqual(msg['cursor']['risk'],'1');self.assertNotIn('wallets',msg)
            event=self.notices()[0]
            peer.cmd(self.owner,'read_margin_call',id=event['id'],through=False)
            ack=ws.next('update');self.assertFalse(ack['marginCallUnread']);self.assertEqual(ack['cursor']['risk'],'2')
            device=secrets.token_hex(32)
            code=self.f.email_proof('device',credentials,device)
            token=self.f.api('/login',data={**credentials,**code},device=device)['token']
            self.assertEqual(ws.next()['code'],401)
            self.f.api('/margin/calls',self.owner,want=401)
            self.f.api('/margin/calls?id='+event['id'],token,device='f'*64,want=401)
            self.assertEqual(self.f.api('/margin/calls?id='+event['id'],token,device=device)['items'][0]['id'],event['id'])

    def test_automatic_rescue_retains_original_notice_support_and_signed_restore(self):
        self.long();self.move(self.owner,'spot',400)
        self.f.cmd(self.owner,'margin_auto_topup',symbol='ETH',enabled=True,ruleRevision='1',expectedRevision='0')
        self.at(1200)
        self.wait_for(lambda:bool(self.notices()))
        notice=self.notices()[0]
        self.assertEqual((notice['severity'],notice['outcome']),('call','recovered'))
        actual=self.f.api('/margin/topups?symbol=ETH',self.owner)['items'][0]
        self.assertEqual(notice['ratio'],actual['beforeRatio']);self.assertEqual(actual['afterRatio'],'1.50')
        key={'type':'margin_call','id':notice['id']}
        self.f.cmd(self.book,'ticket',receipt=key,body='foreign record',want=422)
        ticket=self.f.cmd(self.owner,'ticket',receipt=key,body='请核对这条逐仓风险通知')['id']
        request='/tickets/'+ticket+'/messages'
        self.assertIsNone(self.f.api(request,self.support)['caseReceipt'])
        self.f.cmd(self.support,'claim_ticket',id=ticket)
        facts=self.f.api(request,self.support)['caseReceipt']['initial']['marginCall']
        self.assertEqual((facts['id'],facts['ratio'],facts['markPrice']),(notice['id'],notice['ratio'],'1200'))
        self.f.cmd(self.owner,'read_margin_call',id=notice['id'],through=False)
        self.f.cli('audit-support')
        pin=command(self.f,'ledger-backup-authority')['authority']
        keyfile=self.f.path/'recover-key';recipient=command(self.f,'ledger-recovery-key',str(keyfile))['recipient']
        bundle=self.f.path/'bundle';command(self.f,'backup-ledger',recipient,str(bundle))
        restored=self.f.path/'restored';result=command(self.f,'restore-ledger',str(bundle),pin,str(keyfile),str(restored))
        self.assertEqual(result['mismatches'],0)
        proc=subprocess.run([BIN,'audit-margin-calls'],env={**self.f.env,'EXCHANGE_DB':str(restored/'exchange.sqlite3')},capture_output=True,text=True,check=True)
        self.assertEqual(json.loads(proc.stdout)['events'],1)

    def test_stale_mark_unread_isolation_and_tampered_snapshot_detection(self):
        self.long();self.f.mark_times['ETH']=1
        with closing(sqlite3.connect(self.f.db)) as db,db:db.execute("DELETE FROM spot_reference_samples WHERE symbol='ETH'")
        self.f.prices['ETH']=1200
        time.sleep(11)
        self.assertEqual(self.notices(),[])
        self.f.mark_times.pop('ETH')
        self.wait_for(lambda:bool(self.notices()))
        n=self.notices()[0];self.f.cmd(self.book,'read_margin_call',id=n['id'],through=True,want=404)
        dest=self.f.path/'changed.db'
        with closing(sqlite3.connect(self.f.db)) as src,closing(sqlite3.connect(dest)) as db,db:
            src.backup(db)
            db.execute("UPDATE margin_call_notices SET quote_free=quote_free+100000000000")
            db.execute("UPDATE margin_call_debt_checks SET interest=interest+42 WHERE asset='USDT'")
        r=subprocess.run([BIN,'audit-margin-calls'],env={**self.f.env,'EXCHANGE_DB':str(dest)},capture_output=True,text=True)
        self.assertNotEqual(r.returncode,0)
        self.assertTrue({'wallet_snapshot','trigger','accrued_debt','loan_checkpoint'}<={i['check'] for i in json.loads(r.stdout)['issues']})

    def test_delayed_mail_keeps_latest_severity_and_both_private_receipts(self):
        self.long()
        pickup=self.f.env.pop('EXCHANGE_MAIL_PICKUP')
        self.f.stop();self.f.start()
        self.assertEqual(self.f.api('/auth/mail')['delivery'],'unconfigured')
        try:
            self.at(1200);self.wait_for(lambda:len(self.notices())==1)
            self.at(1080);self.wait_for(lambda:len(self.notices())==2)
            self.assertTrue(all(n['mail']['state']=='queued' and n['mail']['attempts']==0 for n in self.notices()))
        finally:
            self.f.stop();self.f.env['EXCHANGE_MAIL_PICKUP']=pickup;self.f.start()
        self.wait_for(lambda:[n['mail']['state'] for n in self.notices()]==['sent','obsolete'])
        critical,original=self.notices()
        letter=BytesParser(policy=policy.default).parsebytes((self.f.path/'mailbox'/(critical['id']+'.eml')).read_bytes())
        self.assertEqual(letter['Subject'], 'Isolated margin liquidation threshold reached')
        self.assertFalse((self.f.path/'mailbox'/(original['id']+'.eml')).exists())
        self.assertTrue(self.me(self.owner)['marginCallUnread'])
