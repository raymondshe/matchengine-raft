"""Counterparty choices on real HTTP routes, including reservations that precede a block."""
import json
import os
import subprocess
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier

import fixture
from test_email_security import new_device
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_c2c_offers import authorize, booking, take


def restriction(peer, blocked, previous='0', **fields):
    body = dict(kind='c2c_set_block', peer=peer, blocked=blocked, expectedRevision=previous)
    if blocked:
        body['reason'] = 'payment'
    return {**body, **fields}


class CounterpartyBlocks(AdHelpers):
    def setUp(self):
        super().setUp()
        self.seller, self.shop = self.merchant('交易对手甲')
        self.buyer, self.uid, self.credentials = self.user('屏蔽名单本人')
        self.advert = self.ad(self.seller,'7', rails=('bank','alipay','wechat'))

    def save(self, token, body, nonce=None, want=200):
        return self.f.api('/command',token,body,nonce or uuid.uuid4().hex,want=want)

    def own(self, token, peer):
        return self.f.api('/c2c/blocks?peer='+peer,token)['item']

    def check(self):
        result = self.audit()
        self.assertEqual(result['summary']['mismatches'],0,result['items'])
        return result['summary']

    def test_two_directions_previews_legacy_entry_and_unblock_require_requote(self):
        seller2, shop2 = self.merchant('其他可交易商家')
        self.ad(seller2,'8',rails=('bank','alipay','wechat'))
        self.ad(self.seller,'7',side='buy',rails=('bank','alipay','wechat'))
        self.ad(seller2,'6',side='buy',rails=('bank','alipay','wechat'))
        self.credit(self.buyer,15)
        before = (self.wallet(self.buyer),self.wallet(self.seller,field='held'),self.wallet(self.seller,'merchant_bond',field='held'))
        quotes = [self.preview(self.buyer,side=side) for side in ('buy','sell')]
        selected = authorize(self.f,self.buyer,self.advert)
        self.assertEqual([q['merchant'] for q in quotes],[self.shop,self.shop])
        change=self.save(self.seller,restriction(self.uid,True,reason='other',detail='仅屏蔽方看到的说明'))
        self.assertEqual(self.own(self.buyer,self.shop)['revision'],'0')
        public=self.f.api('/c2c/market?owner='+self.shop)
        self.assertNotIn('tradeRestriction',str(public))
        personal=self.f.api('/c2c/market?personal=1&owner='+self.shop,self.buyer)
        self.assertEqual(personal['shop']['tradeRestriction'],'unavailable')
        self.assertTrue(all(ad['tradeRestriction']=='unavailable' for ad in personal['items']))
        self.assertNotIn('仅屏蔽方',str(personal))
        for unit,amount in [('USDT','2'),('CNY','14')]:
            url='/c2c/market?owner='+self.shop+'&channel=bank&unit='+unit+'&amount='+amount
            self.assertEqual([a['id'] for a in self.f.api(url)['items']],[self.advert])
            restricted=self.f.api(url+'&personal=1',self.buyer)['items']
            self.assertEqual([(a['id'],a['tradeRestriction']) for a in restricted],[(self.advert,'unavailable')])
        for rail in ('bank','alipay','wechat'):
            for side in ('buy','sell'):
                self.assertEqual(self.preview(self.buyer,side=side,rail=rail)['merchant'],shop2)
            authorize(self.f,self.buyer,self.advert,channel=rail,want=409)
            self.f.cmd(self.buyer,'p2p_order',ad=self.advert,quantity='2',channel=rail,want=409)
        self.assertEqual(before,(self.wallet(self.buyer),self.wallet(self.seller,field='held'),self.wallet(self.seller,'merchant_bond',field='held')))
        other=self.save(self.buyer,restriction(self.shop,True,reason='terms'))
        mine=self.f.api('/c2c/market?personal=1&owner='+self.shop,self.buyer)
        self.assertEqual(mine['shop']['tradeRestriction'],'mine')
        self.save(self.seller,restriction(self.uid,False,change['revision']))
        self.assertEqual(self.preview(self.buyer)['merchant'],shop2)
        self.save(self.buyer,restriction(self.shop,False,other['revision']))
        for q in quotes:self.place(self.buyer,q,want=409)
        take(self.f,self.buyer,selected,want=409)
        fresh=authorize(self.f,self.buyer,self.advert)
        order=take(self.f,self.buyer,fresh)['id']
        self.assertEqual(self.read(self.buyer,order)['role'],'buyer')
        self.assertEqual(self.check()['checkedCounterpartyOrders'],1)

    def test_in_flight_payment_support_and_two_party_settlement_survive_block(self):
        order=self.f.cmd(self.buyer,'p2p_order',ad=self.advert,channel='wechat',quantity='3')['id']
        self.f.cmd(self.buyer,'p2p_step',id=order,step='paid',payerReference='B-888')
        rev=self.save(self.buyer,restriction(self.shop,True))['revision']
        self.f.cmd(self.buyer,'p2p_message',order=order,body='请核对原单',want=200)
        claim=self.f.cmd(self.buyer,'p2p_step',id=order,step='dispute',issue='release_delay',reason='已付款等待核实')['review']
        self.f.cmd(self.seller,'c2c_appeal_reply',id=order,review=claim,response='agreed')
        self.f.cmd(self.buyer,'c2c_appeal_withdraw',id=order,review=claim,restore='paid')
        self.f.release(self.seller,order)
        self.assertEqual(self.read(self.buyer,order)['counterparty'],{'id':self.shop,'nick':'交易对手甲'})
        self.assertEqual((self.wallet(self.buyer),self.wallet(self.seller,'merchant_bond',field='held')),(3,100))
        self.assertEqual(self.own(self.buyer,self.shop)['revision'],rev)
        self.assertEqual(self.check()['checkedCounterpartyOrders'],0)

    def test_private_list_paging_device_revocation_and_conflicting_edits(self):
        seller2,shop2=self.merchant('第二位交易对手')
        nonce=uuid.uuid4().hex
        first=restriction(self.shop,True,reason='other',detail='只记录在本人名单')
        added=self.save(self.buyer,first,nonce)
        self.assertEqual(self.save(self.buyer,first,nonce),added)
        self.save(self.buyer,{**first,'detail':'另一次操作'},nonce,want=422)
        added2=self.save(self.buyer,restriction(shop2,True))
        one=self.f.api('/c2c/blocks?limit=1',self.buyer)
        self.assertEqual((one['items'][0]['peer'],one['next']),(shop2,added2['revision']))
        self.assertEqual(self.f.api('/c2c/blocks?before='+one['next'],self.buyer)['items'][0]['peer'],self.shop)
        self.f.api('/c2c/blocks?before='+one['next'],seller2,want=422)
        self.assertEqual(self.f.api('/c2c/blocks',self.seller)['items'],[])
        self.f.api('/c2c/blocks?peer='+self.shop+'&limit=2',self.buyer,want=422)
        self.f.api('/c2c/blocks',want=401)
        self.f.api('/c2c/market?personal=1',want=401)
        self.f.api('/c2c/blocks',self.support,want=422)
        self.save(self.buyer,restriction(self.uid,True),want=422)
        self.save(self.seller,restriction(str(uuid.uuid4()),True),want=404)
        self.save(self.seller,restriction(self.uid,True,reason='other'),want=422)
        self.save(self.buyer,restriction(self.shop,False),want=409)
        self.f.stop();self.f.start()
        self.assertEqual(self.own(self.buyer,self.shop)['detail'],first['detail'])
        device=new_device();proof=self.f.email_proof('device',self.credentials,device)
        new=self.f.api('/login',data={**self.credentials,**proof},device=device)['token']
        self.f.api('/c2c/blocks',self.buyer,want=401)
        self.f.api('/c2c/market?personal=1',self.buyer,want=401)
        self.save(self.buyer,restriction(self.shop,False,added['revision']),want=401)
        fresh=self.f.api('/c2c/blocks',new,device=device)
        self.assertEqual(len(fresh['items']),2)
        self.assertEqual(self.check()['blockedRelationships'],2)

    def test_two_process_block_against_booking_and_durable_audit(self):
        start=Barrier(2)
        q=authorize(self.f,self.buyer,self.advert)
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:
            def block():
                start.wait()
                return peer.cmd(self.seller,'c2c_set_block',peer=self.uid,blocked=True,reason='payment',expectedRevision='0')
            def book():
                start.wait()
                response=self.f.api('/command',self.buyer,booking(q),uuid.uuid4().hex,want=(200,409))
                if 'id' not in response:
                    self.assertIn('交易对手',response['error'])
                return response.get('id')
            a=pool.submit(block);b=pool.submit(book)
            rev=a.result()['revision'];oid=b.result()
        if oid:
            self.assertEqual(self.read(self.buyer,oid)['state'],'pending')
            self.f.cmd(self.buyer,'p2p_step',id=oid,step='cancel')
        self.f.cmd(self.buyer,'p2p_order',ad=self.advert,quantity='1',channel='bank',want=409)
        nonce=uuid.uuid4().hex;request=restriction(self.uid,False,rev)
        with second_service(self.f) as peer, ThreadPoolExecutor(2) as pool:
            receipts=list(pool.map(lambda f:f.api('/command',self.seller,request,nonce),[self.f,peer]))
        self.assertEqual(receipts[0],receipts[1])
        after=self.f.cmd(self.buyer,'p2p_order',ad=self.advert,quantity='1',channel='bank')['id']
        self.assertEqual(self.check()['checkedCounterpartyOrders'],1)
        copy=self.f.path/'inconsistent.sqlite3'
        with closing(sqlite3.connect(self.f.db)) as original,closing(sqlite3.connect(copy)) as db,db:
            original.backup(db)
            with self.assertRaises(sqlite3.DatabaseError):db.execute('DELETE FROM c2c_block_bookings')
            db.execute('DROP TRIGGER c2c_block_keep_booking')
            db.execute('UPDATE c2c_block_bookings SET as_of=?',(int(rev),))
        audit=subprocess.run([fixture.BIN,'audit-c2c'],env={**os.environ,'EXCHANGE_DB':str(copy)},capture_output=True,text=True)
        self.assertNotEqual(audit.returncode,0)
        self.assertTrue(any((record:=json.loads(line)).get('account',{}).get('order')==after and
                            'counterparty_booking' in record['account']['checks'] for line in audit.stdout.splitlines()))
