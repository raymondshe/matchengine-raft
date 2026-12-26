"""Fund both sides through the scanner and check authoritative spot prices and settlement."""
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
from urllib.parse import urlencode

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def terms(basis='MARKET_PEG', offset=0):
    return dict(pegPriceType=basis, pegOffsetType='PRICE_LEVEL', pegOffsetValue=offset)


def ticket(side='buy', qty='.01', **extra):
    return dict(venue='spot', wallet='spot', type='limit', symbol='ETH', side=side, quantity=qty) | extra


class SpotPegs(ExpressCase):
    def setUp(self):
        super().setUp()
        self.b, self.bid, self.creds = self.user('peg-buyer')
        self.s, self.sid, _ = self.user('peg-seller')
        self.credit(self.b, 3000)
        self.move(self.b, 'spot', 1500)
        self.credit(self.s, 2, native=True)
        self.move(self.s, 'spot', 2, 'ETH')

    def quote(self, side='buy', who=None, want=200, **extra):
        return self.f.api('/market/spot-peg?' + urlencode(dict(symbol='ETH',side=side) | extra), who, want=want)

    def place_peg(self, token, body, want=200):
        return self.f.cmd(token, 'spot_peg_order', want=want, **body)

    def record(self, token, oid, suffix='', want=200):
        return self.f.api('/orders/receipt?order=' + oid + suffix, token, want=want)

    def check(self, count):
        result = self.f.api('/orders/spot-peg/audit', self.admin)
        self.assertEqual(result, dict(available=True, orders=count, mismatches=0))
        self.assertEqual(command(self.f,'audit-spot-pegs'),result)
        for name in ('audit-wallets','audit-spot-settlements','audit-trade-fees','audit-order-limits'):
            self.assertEqual(command(self.f,name)['mismatches'],0)

    def test_changed_book_actual_fees_resting_reserve_receipts_and_retry(self):
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol='ETH',expected='0',makerPpm=500,takerPpm=1000)
        first=self.order(self.s,'sell','.01',1990)['id']
        self.order(self.s,'sell','.01',2000)
        pick=terms(offset=1)
        preview=self.quote(**pick)
        self.assertEqual(preview['levels'],['1990','2000'])
        self.f.cmd(self.s,'cancel_order',id=first)
        self.place_peg(self.b,ticket(**pick),422)
        self.order(self.s,'sell','.01',2010)
        body=ticket(qty='.03',**pick)
        nonce=uuid.uuid4().hex
        with second_service(self.f) as peer, ThreadPoolExecutor(6) as pool:
            def post(i):
                return (self.f if i%2 else peer).cmd(self.b,'spot_peg_order',nonce=nonce,**body)
            copies=list(pool.map(post,range(6)))
            self.assertTrue(all(x==copies[0] for x in copies))
        r=copies[0]; q=r['spotPeg']; oid=r['id']
        self.assertEqual((r['state'],r['filled'],r['remaining'],q['levels'],q['peggedPrice']),('open','0.02','0.01',['2000','2010'],'2010'))
        self.assertGreater(int(q['bookRevision']),int(preview['bookRevision']))
        self.assertEqual((self.wallet(self.b,'spot'),self.wallet(self.b,'spot',field='held'),self.wallet(self.b,'spot','ETH')),(D('1439.8'),D('20.1'),D('.01998')))
        self.order(self.s,'sell','.01',2030)
        p=self.record(self.b,oid,'&pricingRevision=0')
        self.assertEqual((p['pricing'],p['detail']['spotPeg'],p['detail']['price'],p['executionSummary']['averagePrice']),(q,q,'2010','2005'))
        self.assertEqual(self.f.api('/orders/history',self.b)['items'][0]['spotPeg'],q)
        self.assertEqual(next(x for x in self.f.api('/staff/orders',self.admin) if x['id']==oid)['spotPeg'],q)
        self.record(self.s,oid,'&pricingRevision=0',422)
        self.f.api('/orders/spot-peg/audit',self.s,want=403)
        lookup=self.f.api('/orders/requests/receipt',self.b,dict(kind='spot_peg_order',**body),nonce)
        self.assertEqual(lookup['item'],r)
        chat=self.f.cmd(self.b,'ticket',receipt=dict(type='order',id=oid),body='请核对现货盘口价格')['id']
        self.f.cmd(self.support,'claim_ticket',id=chat)
        self.assertEqual(command(self.f,'audit-support')['mismatches'],0)
        self.f.cmd(self.b,'cancel_order',id=oid)
        self.assertEqual((self.wallet(self.b,'spot'),self.wallet(self.b,'spot',field='held')),(D('1459.9'),0))
        self.check(1)

    def test_all_distinct_levels_sides_freeze_nominal_and_rule_boundaries(self):
        price=lambda i:format(D(1900)+D(i)/100,'f').rstrip('0').rstrip('.') if i else '1900'
        for i in range(101):self.order(self.s,'sell','.003',price(i))
        self.order(self.s,'sell','.003',1900)
        p=self.quote(**terms(offset=100))
        self.assertEqual((p['level'],p['peggedPrice'],len(set(p['levels']))),(101,'1901',101))
        self.assertEqual(self.quote('sell',**terms('PRIMARY_PEG',100))['levels'],p['levels'])
        self.order(self.b,'buy','.02',1800);self.order(self.b,'buy','.02',1810)
        self.assertEqual(self.quote('sell',**terms(offset=1))['levels'],['1810','1800'])
        self.assertEqual(self.quote(pegPriceType='PRIMARY_PEG')['peggedPrice'],'1810')
        before=self.wallet(self.b,'spot')
        for bad in (dict(pegPriceType='bogus'),dict(pegPriceType='PRIMARY_PEG',timeInForce='IOC'),
                    dict(pegPriceType='MARKET_PEG',type='limit_maker'),dict(pegPriceType='MARKET_PEG',type='market'),
                    terms(offset=101),terms(offset=-1),terms(offset=0.5),terms(offset=True),terms(offset='2'),
                    dict(pegOffsetValue=0),dict(pegPriceType='MARKET_PEG',pegOffsetValue=0),
                    dict(pegPriceType='MARKET_PEG',pegOffsetType='PRICE_LEVEL'),dict(pegPriceType='PRIMARY_PEG',price='1'),
                    dict(pegPriceType='MARKET_PEG',price='1901.001'),dict(pegPriceType='MARKET_PEG',chartPrice={}),
                    dict(pegPriceType='MARKET_PEG',quoteOrderQty='5'),dict(pegPriceType='PRIMARY_PEG',venue='perp')):
            self.place_peg(self.b,ticket(**bad),422)
        self.f.cmd(self.b,'order',want=422,**ticket(**terms(),price='1900'))
        self.assertEqual(self.wallet(self.b,'spot'),before)
        r=self.place_peg(self.b,ticket(qty='.303',price='1910',**terms(offset=100)))
        self.assertEqual((r['state'],r['spotPeg']['submittedPrice'],r['spotPeg']['peggedPrice']),('filled','1910','1901'))
        s=self.place_peg(self.s,ticket('sell','.025',timeInForce='IOC',**terms(offset=1)))
        self.assertEqual((s['filled'],s['spotPeg']['levels']),('0.025',['1810','1800']))
        self.f.cmd(self.admin,'user_control',target=self.sid,field='frozen',value=True,reason='核对冻结后盘口')
        self.quote(**terms(),want=422)
        self.f.cmd(self.admin,'user_control',target=self.sid,field='frozen',value=False,reason='核对解冻后盘口')
        self.quote(**terms(),want=422)
        self.check(2)

    def test_repeg_excludes_original_keeps_shared_levels_and_manual_reduce_keeps_fifo(self):
        oid=self.order(self.b,'buy','.03',1950)['id']
        def amend(key,cmd,remaining='.03',want=200,**rules):
            d=self.record(self.b,key)['detail']
            expected={k:d[k] for k in ('revision','price','remaining','quantity')}
            return self.f.cmd(self.b,cmd,id=key,remaining=remaining,venue='spot',symbol='ETH',wallet='spot',expected=expected,want=want,**rules)
        t=terms('PRIMARY_PEG')
        self.quote(who=self.b,order=oid,want=422,**t)
        amend(oid,'spot_peg_amend',want=422,**t)
        self.assertEqual(self.record(self.b,oid)['detail']['reserve'],'58.5')
        self.order(self.b,'buy','.01',1940)
        self.assertEqual(self.quote(who=self.b,order=oid,**t)['peggedPrice'],'1940')
        self.quote(who=self.s,order=oid,want=422,**t)
        shared=self.order(self.b,'buy','.01',1950)['id']
        q=amend(oid,'spot_peg_amend',**t)
        new=q['id']; self.assertNotEqual(new,oid)
        self.assertEqual((q['method'],q['price'],q['spotPeg']['peggedPrice']),('replace','1950','1950'))
        kept=amend(new,'amend_order',remaining='.02',price='1950')
        self.assertEqual((kept['id'],kept['method']), (new,'keep'))
        self.assertEqual(self.record(self.b,new,'&pricingRevision='+q['revision'])['pricing'],q['spotPeg'])
        self.assertEqual(self.f.api('/orders/amendments?order='+new,self.b)['items'][1],q)
        self.assertEqual(self.record(self.b,new)['detail']['pegRevision'],q['revision'])
        self.order(self.s,'sell','.01',1950)
        self.assertEqual(self.record(self.b,shared)['detail']['state'],'filled')
        self.assertEqual(self.record(self.b,new)['detail']['remaining'],'0.02')
        self.f.stop();self.f.start()
        self.check(1)

    def test_margin_cap_repayment_fok_postonly_and_immutable_evidence(self):
        self.credit(self.admin,100);self.f.cmd(self.admin,'fund_pool',asset='USDT',quantity='100')
        self.move(self.b,'margin:ETH',100)
        self.order(self.s,'sell','.02',2000)
        body=ticket(qty='.065',wallet='margin',sideEffectType='AUTO_BORROW_REPAY',autoRepayAtCancel=True,**terms())
        self.place_peg(self.b,body|dict(maxBorrow='29'),422)
        self.place_peg(self.b,body|dict(maxBorrow='30',price='2500'),422)
        r=self.place_peg(self.b,body|dict(maxBorrow='30'))
        self.assertEqual((r['filled'],self.wallet(self.b,'margin:ETH',field='held')),('0.02',90))
        self.f.cmd(self.b,'cancel_order',id=r['id'])
        self.assertEqual((self.wallet(self.b,'margin:ETH'),self.wallet(self.b,'margin:ETH',field='held')),(60,0))
        self.order(self.s,'sell','.01',2010)
        fok=self.place_peg(self.b,ticket(qty='.02',timeInForce='FOK',**terms()))
        self.assertEqual((fok['state'],fok['filled']),('expired','0'))
        ioc=self.place_peg(self.b,ticket(qty='.02',timeInForce='IOC',**terms()))
        self.assertEqual((ioc['state'],ioc['filled'],ioc['remaining']),('expired','0.01','0.01'))
        self.order(self.b,'buy','.01',1900)
        maker=self.place_peg(self.b,ticket(type='limit_maker',**terms('PRIMARY_PEG')))
        self.assertEqual((maker['timeInForce'],maker['state']),('POST_ONLY','open'))
        self.check(4)
        with closing(sqlite3.connect(self.f.db)) as db:
            for action in ('DELETE FROM spot_peg_orders','UPDATE spot_peg_orders SET order_id=order_id','INSERT OR REPLACE INTO spot_peg_orders SELECT * FROM spot_peg_orders'):
                with self.assertRaises(sqlite3.IntegrityError):db.execute(action)
            db.execute("UPDATE commands SET result=json_remove(result,'$.spotPeg') WHERE json_extract(result,'$.id')=? AND json_type(result,'$.spotPeg')='object'",(maker['id'],))
            db.commit()
        self.assertGreater(self.f.api('/orders/spot-peg/audit',self.admin)['mismatches'],0)

    def test_pegged_working_order_arms_only_after_final_fill_and_fixed_stop_executes(self):
        from test_spot_order_lists import pending
        maker,_,_=self.user('peg-working-bid')
        self.credit(maker,500);self.move(maker,'spot',500)
        self.order(maker,'buy','.01',2000)
        self.order(maker,'buy','.11',1890)
        t=terms('PRIMARY_PEG')
        invalid=pending()
        invalid['stopLoss'].update(t)
        self.place_peg(self.b,ticket(qty='.1',followUp=invalid,**t),422)
        self.assertEqual(self.wallet(self.b,'spot',field='held'),0)
        r=self.place_peg(self.b,ticket(qty='.1',followUp=pending(),**t))
        oid=r['id'];self.assertEqual((r['spotPeg']['peggedPrice'],r['orderCapacity']['kind']),('2000','spot_order_list'))
        self.assertEqual(r['followUp']['state'],'waiting')
        self.order(self.s,'sell','.05',2000)
        def item(): return self.f.api('/spot/order-lists?id='+oid,self.b)['items'][0]
        self.assertEqual((item()['state'],item()['working']['filled']),('waiting','0.04'))
        self.order(self.s,'sell','.06',2000)
        self.assertEqual((item()['state'],item()['actual']),('armed','0.1'))
        self.order(self.s,'sell','.01',1890)
        self.assertEqual((item()['winner'],item()['state']),('stopLoss','filled'))
        self.assertEqual(self.wallet(self.b,'spot','ETH',field='held'),0)
        self.check(1)

    def test_email_device_rotation_blocks_old_command_and_original_receipt_replays_on_new_device(self):
        from test_email_security import new_device
        self.order(self.s,'sell','.03',2000)
        body=dict(kind='spot_peg_order',**ticket(**terms()))
        nonce=uuid.uuid4().hex
        r=self.f.api('/command',self.b,body,nonce)
        prior=self.wallet(self.b,'spot')
        device=new_device()
        self.assertEqual(self.f.api('/login',data=self.creds,device=device),{'step':'verify_device'})
        proof=self.f.email_proof('device',self.creds,device)
        with second_service(self.f) as peer:
            token=peer.api('/login',data=self.creds|proof,device=device)['token']
            for api in (self.f,peer):
                api.api('/command',self.b,body,uuid.uuid4().hex,401)
                api.api('/orders/requests/receipt',self.b,body,nonce,401)
                api.api('/orders/receipt?order='+r['id'],self.b,want=401)
                self.assertEqual(api.api('/command',token,body,nonce,device=device),r)
                self.assertEqual(api.api('/orders/requests/receipt',token,body,nonce,device=device)['item'],r)
            posted=peer.api('/command',token,body,uuid.uuid4().hex,device=device)
            self.assertNotEqual(r['id'],posted['id'])
            current=self.f.api('/me',token,device=device)
            balance=next(x['free'] for x in current['wallets'] if x['wallet']=='spot' and x['asset']=='USDT')
            self.assertEqual(D(balance),prior-20)
        self.check(2)

    def test_pre_feature_archive_is_readable_and_lost_evidence_fails_offline_audit(self):
        def old_copy(label):
            target=self.f.path/(label+'.sqlite3')
            with closing(sqlite3.connect(self.f.db)) as source,closing(sqlite3.connect(target)) as copy:
                source.backup(copy)
                copy.execute('DROP INDEX commands_spot_peg')
                copy.execute('DROP TABLE spot_peg_orders')
                copy.commit()
            return target
        older=old_copy('no-peg-history')
        self.assertEqual(command(self.f,'audit-spot-pegs',db=older),dict(available=False,orders=0,mismatches=0))
        self.order(self.s,'sell','.01',2000)
        self.place_peg(self.b,ticket(**terms()))
        missing=old_copy('missing-peg-evidence')
        self.assertIn('不一致',command(self.f,'audit-spot-pegs',db=missing,ok=False))
        self.check(1)

    def test_selected_own_occupied_level_prevents_self_trade_and_refunds_open_risk(self):
        self.credit(self.b,1,native=True);self.move(self.b,'spot',1,'ETH')
        own=self.order(self.b,'sell','.03',1995)['id']
        self.order(self.s,'sell','.01',1990)
        self.order(self.s,'sell','.01',2000)
        r=self.place_peg(self.b,ticket(qty='.03',selfTradePreventionMode='EXPIRE_TAKER',**terms(offset=1)))
        self.assertEqual(r['spotPeg']['levels'],['1990','1995'])
        self.assertEqual((r['state'],r['filled'],r['preventedQuantity']),('expired_in_match','0.01','0.02'))
        self.assertEqual(self.record(self.b,own)['detail']['remaining'],'0.03')
        receipt=self.record(self.b,r['id'])
        self.assertEqual(receipt['executionSummary']['count'],'1')
        self.assertEqual(receipt['items'][0]['price'],'1990')
        event,=self.f.api('/orders/prevented-matches?order='+r['id'],self.b)['items']
        self.assertEqual((event['maker']['id'],event['taker']['released']),(own,'39.9'))
        self.assertEqual((self.wallet(self.b,'spot'),self.wallet(self.b,'spot',field='held')),(D('1480.1'),0))
        self.assertEqual(self.f.api('/orders/prevented-matches/'+event['id']+'/audit',self.admin)['mismatches'],0)
        self.check(1)
