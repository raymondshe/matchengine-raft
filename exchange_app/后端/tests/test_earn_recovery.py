"""Uncertain outcomes, reports and sandbox isolation for flexible subscriptions."""
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
from decimal import Decimal as D
from threading import Barrier

import test_earn as earn
from test_platform import PlatformCase
from statement_fixture import read_statement
from test_c2c_incoming import second_service

class Resolution(PlatformCase):
    setUpClass=classmethod(lambda cls:None)
    setUp=earn.Earn.setUp
    integrity=earn.Earn.integrity
    launch=earn.Earn.launch

    def test_disconnected_original_and_late_packet_are_mutually_exclusive(self):
        f=self.f
        f.cmd(self.admin,'sandbox_admin_fund',want=422)
        self.assertIsNone(f.api('/earn',self.admin)['sandboxGrant'])
        p=self.launch()
        route='/earn/requests/resolve'
        intent={'kind':'earn_subscribe',**earn.deposit(p,'10')}
        unposted=earn.key()
        for _ in range(2):
            self.assertEqual(f.api(route,self.a,intent,unposted)['status'],'abandoned')
        f.api('/command',self.a,intent,unposted,want=409)
        n=earn.key()
        receipt=f.api('/command',self.a,intent,n)
        self.assertEqual(f.api(route,self.a,intent,n)['item'],receipt)
        self.assertEqual(f.api('/command',self.a,intent,n),receipt)
        f.api(route,self.a,{**intent,'amount':'9'},n,want=422)
        f.api(route,self.a,dict(kind='transfer'),earn.key(),want=422)
        other=self.user("earn-lookup")[0]
        self.assertEqual(f.api(route,other,intent,n)['status'],'abandoned')
        self.assertEqual(f.api(route,self.a,intent,n)['item'],receipt)
        count=1
        with second_service(f) as peer, ThreadPoolExecutor(2) as pool:
            for _ in range(12):
                gate=Barrier(2)
                operation=earn.key()
                def contender(service,url):
                    gate.wait()
                    return service.api(url,self.a,intent,operation,want=(200,409) if url=='/command' else 200)
                op=pool.submit(contender,peer,'/command')
                decision=pool.submit(contender,f,route)
                item,result=op.result(),decision.result()
                if result['status']=='posted':
                    self.assertEqual(item,result['item'])
                    count+=1
                else:
                    self.assertEqual(result['status'],'abandoned')
                    self.assertNotIn('id',item)
        self.assertEqual(self.wallet(self.a,'earn'),10*count)
        self.assertEqual(self.integrity(),count+1)

    def test_account_statement_separates_principal_and_rewards(self):
        f=self.f
        p=self.launch()
        one=f.cmd(self.a,'earn_subscribe',**earn.deposit(p,'800'))
        self.wait_for(lambda:f.api('/earn',self.a)['products'][0]['position']['pending']!='0')
        two=f.cmd(self.a,'earn_redeem',product=p,amount='300',account='spot')
        self.assertGreater(D(two['reward']),0)
        today=datetime.now(timezone(timedelta(hours=8))).date().isoformat()
        def ledger(account):
            q=dict(kind="ledger",account=account,startDate=today,endDate=today,asset="USDT")
            report=f.api('/statements',self.a,q,earn.key())["item"]['id']
            self.wait_for(lambda:any(r['id']==report and r['state']=='ready' for r in f.api('/statements',self.a)['items']))
            return read_statement(f,self.a,report)
        rows=ledger('earn')
        self.assertEqual([(r['钱包'],r['业务编号'],D(r['可用变动'])) for r in rows],[('活期赚币',one['id'],800),('活期赚币',two['id'],-300)])
        spot=ledger('spot')
        self.assertEqual({r['业务编号'] for r in spot},{two['id']})
        self.assertEqual(sum(D(r['可用变动']) for r in spot),300+D(two['reward']))
        self.assertEqual(self.integrity(),3)

class Sandbox(PlatformCase):
    sandbox=True
    def test_sandbox_admin_grant_is_bounded_and_does_not_change_customer_permissions(self):
        f=self.f
        a,uid,_=self.user('earn-sandbox')
        self.assertFalse(f.api('/earn',self.admin)['sandboxGrant']['claimed'])
        for token in [a,self.support]:
            f.cmd(token,"sandbox_admin_fund",want=403)
        f.cmd(self.admin,'sandbox_fund',want=422)
        with second_service(f) as peer, ThreadPoolExecutor(4) as ex:
            reports=list(ex.map(lambda s:s.cmd(self.admin,'sandbox_admin_fund'),[f,peer,peer,f]))
        self.assertTrue(all(r['claimed'] for r in reports))
        self.assertEqual(self.wallet(self.admin),1000)
        self.assertTrue(f.api('/earn',self.admin)['sandboxGrant']['claimed'])
        self.assertIsNone(f.api('/earn',a)['sandboxGrant'])
        f.cmd(a,'sandbox_fund')
        params=earn.terms(cap='1234.56789012',personal='500',minutes=180)
        p=f.cmd(self.admin,'earn_publish',**params)['product']
        f.cmd(a,'earn_subscribe',**earn.deposit(p,'500'))
        self.assertEqual(self.wallet(a,'earn'),500)
        self.assertEqual(self.wallet(self.admin)+D(params['budget']),1000)
        self.assertEqual(f.api('/staff/ledger/audit',self.admin)['mismatches'],0)
        f.cli('audit-wallets')
