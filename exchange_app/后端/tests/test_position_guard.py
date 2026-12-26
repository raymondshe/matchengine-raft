"""Per-lot futures alerts, explicit lifetime limits and fallback to normal liquidation."""
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
from urllib.parse import urlencode

import test_position_margin as margin
from fixture import Instance
from test_platform import PlatformCase


class Guard(PlatformCase):
    sandbox = True
    user_with_funds = margin.PositionMargin.user_with_funds
    deal = margin.PositionMargin.deal

    @classmethod
    def setUpClass(cls):
        pass

    def setUp(self):
        self.f = Instance(sandbox=True).__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.admin = self.f.api('/login', data=self.f.staff['平台管理员'])['token']
        self.support = self.f.api('/login', data=self.f.staff['客服坐席'])['token']

    def snapshot(self, t, lot, want=200):
        return self.f.api('/positions/guard?contract=' + lot, t, want=want)

    def save(self, t, lot, mode='auto', cap='9', keep='800', stamp=None, **opts):
        stamp = stamp or self.snapshot(t, lot)['policy']['stamp']
        return self.f.cmd(t, 'position_guard', contract=lot, mode=mode, stamp=stamp,
                          cap=cap, keepFree=keep, **opts)

    def history(self, t, route='history', want=200, **query):
        return self.f.api('/positions/guard/'+route+'?'+urlencode(query), t, want=want)

    def stage(self, t, price, state):
        self.f.perp_prices['SOL'] = price
        self.f.index_prices['SOL'] = price
        def seen():
            rows = self.history(t)['items']
            return rows and rows[0]['state'] == state and rows[0]['mark'] == str(price)
        self.wait_for(seen)
        return self.history(t)['items'][0]

    def audit(self, count):
        doc = self.f.api('/staff/ledger/audit', self.admin)
        self.assertEqual(doc['mismatches'], 0, doc)
        self.assertEqual(doc['guardEvents'], count)
        self.f.cli('audit-wallets')
        self.f.cli('audit-insurance')

    def test_live_warning_and_rescue_idempotency_and_private_receipt(self):
        a, aid, b, _, lot = self.deal('SOL','1','100')
        x, _ = self.user_with_funds('outsider')
        q = self.snapshot(a, lot)
        self.assertEqual((q['policy']['mode'],q['risk']['level'],q['risk']['ratioPercent']),('off','normal','5.00'))
        self.snapshot(x, lot, 422)
        self.snapshot('', lot, 401)
        self.history(self.support, scope='platform', want=403)
        self.history(a, uid=aid, want=422)
        stamp = q['policy']['stamp']
        self.save(b, lot, stamp=stamp, want=422)
        self.save(a, lot, cap='0', want=422)
        self.save(a, lot, mode='alert', want=422)
        nonce = uuid.uuid4().hex
        with ThreadPoolExecutor(4) as pool:
            responses = list(pool.map(lambda _: self.save(a, lot, stamp=stamp, nonce=nonce),range(4)))
        self.assertEqual(len(set(r['id'] for r in responses)),1)
        self.save(a, lot, stamp=stamp, want=422)
        self.assertEqual(self.wallet(a,'futures'),890)
        close = self.order(a,'sell','.4','110',sym='SOL',venue='perp',intent='close',contract=lot)['id']
        warning = self.stage(a,90.75,'warning')
        self.assertEqual((warning['equity'],warning['amount'],warning['movement']),('0.75','0',None))
        self.assertTrue(self.me(a)['positionGuardUnread'])
        self.assertFalse(self.me(b)['positionGuardUnread'])
        self.assertEqual(self.snapshot(a,lot)['risk']['level'],'warning')
        mine = self.f.api('/positions/history?state=open&selected='+lot,a)['selected']
        self.assertEqual((mine['guardMode'],mine['guardRisk']['level']),('auto','warning'))
        self.assertEqual(self.me(b)['contracts'][0]['guardMode'],'off')
        added = self.stage(a,90.3,'added')
        self.assertEqual((added['amount'],added['marginAfter'],added['remaining']),('8.73','18.73','0.27'))
        self.assertEqual((added['freeBefore'],added['freeAfter'],added['authorization']),('890','881.27',responses[0]['id']))
        self.assertEqual(self.wallet(a,'futures'),Decimal('881.27'))
        self.assertEqual(self.wallet(b,'futures'),880)
        self.assertEqual(next(o for o in self.me(a)['orders'] if o['id']==close)['state'],'open')
        self.assertEqual(self.history(b)['items'],[])
        self.assertEqual(self.history(self.admin,scope='platform',uid=aid,limit=1)['items'],[added])
        self.assertEqual(self.history(a, before=added['seq'])['items'],[warning])
        change = self.f.api('/positions/margin/history?contract='+lot,a)['items'][0]
        self.assertTrue(change['automatic'])
        self.assertEqual(change['id'],added['id'])
        self.f.cmd(b,'read_position_guard',id=added['id'],want=422)
        key = {'type':'position_guard','id':added['id']}
        self.f.cmd(b,'ticket',receipt=key,body='外部凭证',want=422)
        ticket = self.f.cmd(a,'ticket',receipt=key,body='请核对合约保护扣款')['id']
        path = '/tickets/'+ticket+'/messages'
        self.assertIsNone(self.f.api(path,self.support)['caseReceipt'])
        self.f.cmd(self.support,'claim_ticket',id=ticket)
        card = self.f.api(path,self.support)['caseReceipt']['initial']
        self.assertEqual((card['id'],card['amount']),(added['id'],'8.73'))
        self.assertFalse({'cap','keepFree','freeBefore','freeAfter','read','remaining','spent'} & card.keys())
        for row in [added,warning,added]:
            self.f.cmd(a,'read_position_guard',id=row['id'])
        self.assertFalse(self.me(a)['positionGuardUnread'])
        self.assertEqual(self.history(a,unread='true')['items'],[])
        self.f.cli('audit-support')
        self.save(a,lot,'off','0','0')
        self.save(a,lot,cap='8.73',want=422)
        self.save(a,lot,cap='10')
        self.assertEqual(self.snapshot(a,lot)['policy']['remaining'],'1.27')
        self.audit(2)

    # Effective protection is bound to this lot only.

    def test_short_partial_and_movement_linkage(self):
        from test_ledger_recovery import command
        a, _, b, _, lot = self.deal('SOL','1','100')
        other,_ = self.user_with_funds('newbuyer')
        self.save(b,lot,cap='30',keep='850')
        old = self.snapshot(b,lot)['policy']['stamp']
        self.order(a,'sell','.5','100',sym='SOL',venue='perp',intent='close',contract=lot)
        self.order(other,'buy','.5','100',sym='SOL',venue='perp',leverage=5)
        self.save(b,lot,stamp=old,want=422)
        carried = next(p['id'] for p in self.f.api('/positions/risk?symbol=SOLUSDT',b)['positions'] if p['id']!=lot)
        self.assertEqual(self.snapshot(b,carried)['policy']['mode'],'off')
        event = self.stage(b,119.7,'added')
        self.assertEqual((event['contract'],event['quantity'],event['amount']),(lot,'0.5','11.82'))
        self.assertEqual(len(self.history(b,'settings',active='true')['items']),1)
        self.audit(1)
        for i,statement in enumerate([
            "UPDATE perp_guard_events SET amount=amount+1",
            "UPDATE movements SET ref='broken' WHERE reason='合约自动追加保证金'",
            "UPDATE perp_guard_rules SET keep_free=0",
            "DROP TABLE perp_guard_heads"
        ]):
            path = self.f.path/f'copied-{i}.db'
            with closing(sqlite3.connect(self.f.db)) as src, closing(sqlite3.connect(path)) as copy, copy:
                src.backup(copy)
                if statement.startswith('UPDATE perp_guard_'):
                    with self.assertRaises(sqlite3.IntegrityError):
                        copy.execute(statement)
                    copy.execute('DROP TRIGGER '+('perp_guard_lock_event' if 'events' in statement else 'perp_guard_lock_rule'))
                copy.execute(statement)
            command(self.f,'audit-wallets',db=path,ok=False)

    def test_alert_only_balance_limit_and_gap_fall_back_without_spending(self):
        actors = []
        for mode,cap,keep,state in [('alert','0','0','alert'),('auto','0.1515','0','limit'),
                                    ('auto','10','889.9','balance'),('auto','0.2','0','added')]:
            a, _, b, _, lot = self.deal('SOL','1','100')
            self.save(a,lot,mode,cap,keep)
            actors.append((a,lot,state))
        for a,lot,state in actors:
            e = self.stage(a,90.3,state)
            self.assertEqual(e['amount'],'0.2' if state=='added' else '0')
            if state!='added':
                self.assertIsNone(e['movement'])
                self.assertEqual(self.history(a,'settings',active='true')['items'],[])
                self.assertTrue(self.f.api('/positions/liquidations',a)['items'])
        self.audit(4)
        self.assertEqual(self.me(actors[-1][0])['contracts'][0]['guardMode'],'exhausted')
        end = self.stage(actors[-1][0],89.8,'depleted')
        self.assertIsNone(end['movement'])
        self.assertEqual(end['spent'],'0.2')
        self.audit(5)

    def test_freeze_requires_fresh_consent_and_rearm_after_recovery(self):
        a, aid, _, _, lot = self.deal('SOL','1','100')
        self.save(a,lot)
        before = self.snapshot(a,lot)['policy']['stamp']
        for frozen in [True,False]:
            self.f.cmd(self.admin,'user_control',target=aid,field='frozen',value=frozen,reason='检查保护状态')
            if frozen:
                self.save(a,lot,want=403)
            self.assertTrue(self.snapshot(a,lot)['policy']['revoked'])
            self.assertEqual(self.history(a,'settings',active='true')['items'],[])
        self.save(a,lot,stamp=before,want=422)
        self.save(a,lot,mode='alert',cap='0',keep='0')
        first = self.stage(a,90.75,'warning')
        self.f.perp_prices['SOL'] = 90.7
        self.wait_for(lambda:self.snapshot(a,lot)['mark']['price']=='90.7')
        self.assertEqual(self.history(a)['items'],[first])
        self.f.perp_prices['SOL'] = 95
        self.wait_for(lambda:self.snapshot(a,lot)['risk']['level']=='normal')
        next_event = self.stage(a,90.6,'warning')
        self.assertNotEqual(first['id'],next_event['id'])
        self.audit(2)

    def test_atomic_rollback_between_margin_and_receipt(self):
        a, _, b, _, lot = self.deal('SOL','1','100')
        self.save(a,lot)
        with closing(sqlite3.connect(self.f.db)) as c, c:
            c.execute("""CREATE TRIGGER test_guard_rollback BEFORE INSERT ON perp_guard_events
                      BEGIN SELECT RAISE(ABORT,'injected receipt failure'); END""")
        attempts = self.f.perp_mark_requests
        self.f.perp_prices['SOL'] = self.f.index_prices['SOL'] = 90.3
        self.wait_for(lambda:self.f.perp_mark_requests >= attempts+2, seconds=36)
        self.assertEqual(self.wallet(a,'futures'),890)
        self.assertEqual(self.history(a)['items'],[])
        with closing(sqlite3.connect(self.f.db)) as c, c:
            self.assertEqual(c.execute('SELECT count(*) FROM position_margin_changes').fetchone()[0],0)
            c.execute('DROP TRIGGER test_guard_rollback')
        self.stage(a,90.3,'added')
        self.assertEqual(self.wallet(a,'futures'),Decimal('881.27'))
        self.audit(1)

    # Simultaneous workers must not create a second wallet mutation.

    def test_two_workers_private_stream_restart_and_restore(self):
        from test_account_stream import PrivateSocket, SNAPSHOT
        from test_c2c_incoming import second_service
        from test_ledger_recovery import command
        a, _, b, _, lot = self.deal('SOL','1','100')
        auth = self.save(a,lot)
        baseline = self.f.api(SNAPSHOT+'&riskStream=1&c2cStream=1',a)['accountStream']['cursor']
        self.f.stop()
        self.f.start()
        with second_service(self.f) as peer, closing(PrivateSocket(peer)) as ws:
            self.assertEqual(ws.subscribe(ws.proof(self.f,a),baseline)['event'],'ready')
            event = self.stage(a,90.3,'added')
            update = ws.next('update')
            self.assertEqual(update['cursor']['risk'],'1')
            self.assertTrue(update['positionGuardUnread'])
            self.assertFalse(update['marginCallUnread'])
            self.assertEqual(event['authorization'],auth['id'])
            peer.cmd(a,'read_position_guard',id=event['id'])
            ack = ws.next('update')
            self.assertEqual(ack['cursor']['risk'],'2')
            self.assertFalse(ack['positionGuardUnread'])
            self.assertEqual(len(self.history(a)['items']),1)
            self.assertEqual(self.history(b)['items'],[])
        self.audit(1)
        pin=command(self.f,'ledger-backup-authority')['authority']
        keyfile=self.f.path/'recover-key'
        recipient=command(self.f,'ledger-recovery-key',str(keyfile))['recipient']
        bundle=self.f.path/'bundle'
        command(self.f,'backup-ledger',recipient,str(bundle))
        restored=self.f.path/'restored'
        result=command(self.f,'restore-ledger',str(bundle),pin,str(keyfile),str(restored))
        self.assertEqual(result['mismatches'],0)
        report=command(self.f,'audit-wallets',db=restored/'exchange.sqlite3')
        self.assertEqual((report['guardEvents'],report['mismatches']),(1,0))

    # A mark can touch more lots than one worker slice can settle.

    def test_interrupted_batch_replays_each_lot_once_at_its_original_price(self):
        from test_risk_clearing import RiskClearing
        a, _ = self.user_with_funds('many-long')
        b, _ = self.user_with_funds('many-short')
        for _ in range(27):
            self.order(a,'buy','.2',100,sym='SOL',venue='perp',leverage=10)
            self.order(b,'sell','.2',100,sym='SOL',venue='perp',leverage=5)
        lots = [r['id'] for r in self.me(a)['contracts']]
        self.assertEqual(len(lots),27)
        for lot in lots:
            self.save(a,lot,cap='2',keep='740')
        clearing = RiskClearing()
        clearing.f = self.f
        clearing.fault_after_first_slice('perp_guard_events')
        self.f.perp_prices['SOL'] = self.f.index_prices['SOL'] = 90.3
        self.wait_for(lambda:bool(self.history(a)['items']))
        started = self.history(a,limit=80)['items']
        self.assertTrue(0<len(started)<len(lots))
        self.f.stop()
        clearing.sql('DROP TRIGGER fixture_unposted_slice')
        self.f.perp_prices['SOL'] = self.f.index_prices['SOL'] = 100
        self.f.start()
        self.wait_for(lambda:len(self.history(a,limit=80)['items'])==27)
        items = self.history(a,limit=80)['items']
        self.assertEqual({r['contract'] for r in items},set(lots))
        self.assertEqual(len({r['movement'] for r in items}),27)
        self.assertEqual({r['amount'] for r in items},{'1.746'})
        self.assertEqual({r['markAt'] for r in items},{started[0]['markAt']})
        page = self.history(a)
        self.assertEqual(page['items']+self.history(a,before=page['next'])['items'],items)
        self.assertEqual(self.wallet(a,'futures'),Decimal('798.858'))
        self.assertEqual(self.wallet(b,'futures'),792)
        self.audit(27)
