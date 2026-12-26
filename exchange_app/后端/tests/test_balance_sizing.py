"""Funded allocation quotes and hard percentage limits through the normal HTTP command path."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal as D
import sqlite3
import uuid

from test_platform import PlatformCase
from test_spot_order_lists import pending


class BalanceSizing(PlatformCase):
    def setUp(self):
        self.accounts = {}

    def account(self, label, usdt=0, eth=0, wallet='spot'):
        t, uid, _ = self.user(label)
        self.accounts[uid] = t
        for coin, n in [('USDT', usdt), ('ETH', eth)]:
            if n:
                self.credit(t, n, native=coin == 'ETH')
                self.move(t, wallet, n, coin)
        return t

    def tearDown(self):
        with closing(sqlite3.connect(self.f.db)) as db:
            for uid, oid in db.execute("SELECT uid,id FROM orders WHERE state='open'").fetchall():
                if uid in self.accounts:
                    self.f.cmd(self.accounts[uid], 'cancel_order', id=oid)
        audit = self.f.api('/orders/limits/audit', self.admin)
        self.assertEqual((audit['mismatches'], audit['balanceDifferences']), (0, 0), audit)
        super().tearDown()

    def terms(self, **patch):
        return dict(
            dict(
                venue='spot',
                wallet='spot',
                symbol='ETH',
                side='buy',
                type='limit',
                price='1999.99',
                unit='base',
                percent=37,
                leverage=1,
            ),
            **patch,
        )

    def size(self, t, terms, want=200):
        return self.f.api('/orders/balance-size', t, data=terms, want=want)

    def ticket(self, terms, q):
        b = {k: v for k, v in terms.items() if k not in ('percent', 'unit')}
        b['quoteOrderQty' if terms['unit'] == 'quote' else 'quantity'] = q['input']
        b.update(
            orderKind='spot_peg_order' if 'pegPriceType' in b else 'order',
            balanceLimit=dict(percent=q['percent'], amount=q['limit'], asset=q['asset']),
            feeRevision=q['feeRevision'],
        )
        if terms['unit'] == 'quote' and b['side'] == 'sell':
            b['maxSellQuantity'] = q['used']
        if b.get('sideEffectType') in ('MARGIN_BUY', 'AUTO_BORROW_REPAY'):
            b['maxBorrow'] = q['borrow']
        return b

    def test_read_only_choice_exact_steps_retry_and_concurrent_wallet_change(self):
        t = self.account('分配余额', 50)
        other = self.account('独立委托', 100)
        terms = self.terms()
        for pct in (0, 101, 1.2, True):
            self.size(t, {**terms, 'percent': pct}, 422)
        self.size('', terms, 401)
        self.size(t, {**terms, 'uid': self.me(other)['user']['id']}, 422)
        q = self.size(t, terms)
        self.assertEqual(
            (q['limit'], q['used'], q['input'], q['borrow']), ('18.5', '18.399908', '0.0092', '0')
        )
        self.assertFalse(self.size(t, {**terms, 'percent': 1})['usable'])
        self.assertEqual(self.wallet(t, 'spot'), 50)
        b = self.ticket(terms, q)
        nonce = uuid.uuid4().hex
        result = self.f.cmd(t, 'balance_order', nonce=nonce, **b)
        self.assertEqual(self.f.cmd(t, 'balance_order', nonce=nonce, **b), result)
        posted = self.f.api('/orders/requests/receipt', t, data={'kind': 'balance_order', **b}, nonce=nonce)
        self.assertEqual((posted['status'], posted['item']), ('posted', result))
        self.assertEqual(result['balanceSizing']['used'], q['used'])
        self.assertEqual(self.wallet(t, 'spot', field='held'), D(q['used']))
        self.f.cmd(t, 'balance_order', want=422, **b)
        self.f.cmd(t, 'cancel_order', id=result['id'])
        self.assertEqual(self.wallet(t, 'spot'), 50)
        self.assertEqual(
            self.f.api('/orders/receipt?order=' + result['id'], t)['detail']['balanceSizing'],
            result['balanceSizing'],
        )
        self.f.api('/orders/receipt?order=' + result['id'], other, want=422)
        self.f.cmd(t, 'order', want=422, **b)
        half = self.terms(percent=50)
        quote = self.size(t, half)
        with ThreadPoolExecutor(6) as pool:
            out = list(
                pool.map(
                    lambda _: self.f.cmd(t, 'balance_order', want=(200, 422), **self.ticket(half, quote)),
                    range(6),
                )
            )
        self.assertEqual(sum('id' in r for r in out), 1)

    def test_regular_open_ticket_and_frozen_account(self):
        customer = self.account('开仓与设备保护', 50)
        terms = self.terms(intent='open', contract='')
        q = self.size(customer, terms)
        self.assertIsNone(q['contract'])
        self.assertEqual(self.size(customer, {k: v for k, v in terms.items() if k != 'leverage'}), q)
        for change in [
            dict(contract=123),
            dict(contract='elsewhere'),
            dict(intent='close'),
            dict(leverage='3'),
            dict(leverage=1.3),
            dict(leverage=True),
        ]:
            self.size(customer, {**terms, **change}, 422)
        self.f.cmd(
            self.admin, 'user_control', target=q['owner'], field='frozen', value=True, reason='测试账户冻结'
        )
        self.size(customer, terms, 403)
        self.f.cmd(customer, 'balance_order', want=403, **self.ticket(terms, q))
        self.assertEqual(self.wallet(customer, 'spot'), 50)

    def test_parent_percentage_through_spot_oco_and_perp_exit_link(self):
        buyer = self.account('比例附带止盈止损', 20)
        terms = self.terms(price='2000', percent=50)
        q = self.size(buyer, terms)
        b = {**self.ticket(terms, q), 'orderKind': 'spot_order_list', 'followUp': pending()}
        result = self.f.cmd(buyer, 'balance_order', **b)
        self.assertEqual((result['followUp']['state'], result['balanceSizing']['used']), ('waiting', '10'))
        self.order(self.account('组合对手', eth='.005'), 'sell', '.005', '2000')
        proof = self.f.api('/orders/receipt?order=' + result['id'], buyer)['detail']
        self.assertEqual(proof['balanceSizing'], result['balanceSizing'])
        self.assertEqual(self.wallet(buyer, 'spot', 'ETH', field='held'), D('.005'))
        trader = self.account('比例合约保护单', 20, wallet='futures')
        terms = self.terms(venue='perp', wallet='futures', symbol='SOL', price='100', leverage=3, percent=50)
        q = self.size(trader, terms)
        b = {
            **self.ticket(terms, q),
            'orderKind': 'perp_entry_order',
            'entryExit': dict(workingType='mark', takeProfit='105', stopLoss='95'),
        }
        order = self.f.cmd(trader, 'balance_order', **b)
        self.assertEqual(
            (order['entryExit']['state'], order['balanceSizing']['used']), ('waiting', q['used'])
        )

    def test_quote_market_buy_caps_spending_and_releases_unused_funds(self):
        t = self.account('百分比市价买入', 20)
        maker = self.account('少量卖方', eth='.003')
        self.order(maker, 'sell', '.003', '2000')
        terms = self.terms(type='market', price='2010', percent=50, unit='quote')
        q = self.size(t, terms)
        self.assertEqual((q['input'], q['limit'], q['used']), ('10', '10', '10'))
        r = self.f.cmd(t, 'balance_order', **self.ticket(terms, q))
        self.assertEqual(
            (r['filled'], r['quoteOrder']['gross'], r['balanceSizing']['used']), ('0.003', '6', '10')
        )
        self.assertEqual(self.wallet(t, 'spot'), 14)
        self.assertEqual(self.wallet(t, 'spot', field='held'), 0)

    def test_peg_reprices_against_the_confirmed_cap_even_after_more_funds_arrive(self):
        t = self.account('资金取价', 40)
        m = self.account('盘口卖单', eth='0.1')
        a = self.order(m, 'sell', '.02', '2000')
        terms = self.terms(
            percent=50, pegPriceType='MARKET_PEG', pegOffsetType='PRICE_LEVEL', pegOffsetValue=0
        )
        del terms['price']
        q = self.size(t, terms)
        self.assertEqual((q['input'], q['used']), ('0.01', '20'))
        self.f.cmd(m, 'cancel_order', id=a['id'])
        self.order(m, 'sell', '.02', '2100')
        self.credit(t, 100)
        self.move(t, 'spot', 100)
        self.f.cmd(t, 'balance_order', want=422, **self.ticket(terms, q))
        fresh = self.size(t, terms)
        self.assertEqual(fresh['limit'], '70')
        r = self.f.cmd(t, 'balance_order', **self.ticket(terms, fresh))
        self.assertEqual((r['filled'], r['state'], r['balanceSizing']['price']), ('0.02', 'open', '2100'))

    def test_quote_sell_uses_real_bids_budget_self_trade_and_market_price_drift(self):
        t = self.account('按金额卖', usdt=50, eth='.0151')
        m = self.account('真实对手', 100)
        self.order(t, 'buy', '.003', '2010')
        best = self.order(m, 'buy', '.004', '2005')
        self.order(m, 'buy', '.02', '2000')
        terms = self.terms(
            side='sell',
            type='market',
            price='1950',
            percent=50,
            unit='quote',
            selfTradePreventionMode='EXPIRE_MAKER',
        )
        q = self.size(t, terms)
        self.assertEqual((q['limit'], q['used'], q['input']), ('0.00755', '0.0075', '15.02'))
        self.f.cmd(m, 'cancel_order', id=best['id'])
        self.f.cmd(m, 'cancel_order', id=next(o['id'] for o in self.me(m)['orders'] if o['state'] == 'open'))
        self.order(m, 'buy', '.02', '1950')
        self.f.cmd(t, 'balance_order', want=422, **self.ticket(terms, q))
        fresh = self.size(t, terms)
        r = self.f.cmd(t, 'balance_order', **self.ticket(terms, fresh))
        self.assertEqual(
            (r['filled'], r['quoteOrder']['gross'], r['balanceSizing']['used']),
            ('0.0075', '14.625', '0.0075'),
        )
        self.assertEqual(self.wallet(t, 'spot', 'ETH'), D('.0076'))

    def test_margin_auto_borrow_amount_is_scoped_to_the_isolated_pair(self):
        t = self.account('逐仓比例', 20, wallet='margin:ETH')
        self.credit(self.admin, 80)
        self.f.cmd(self.admin, 'fund_pool', asset='USDT', quantity='80')
        terms = self.terms(wallet='margin:ETH', sideEffectType='AUTO_BORROW_REPAY', price='2000', percent=75)
        q = self.size(t, terms)
        self.assertEqual(
            (q['available'], q['borrowable'], q['limit'], q['input'], q['borrow']),
            ('20', '40', '45', '0.0225', '25'),
        )
        b = self.ticket(terms, q)
        self.f.cmd(t, 'balance_order', want=422, **{**b, 'maxBorrow': '24.99'})
        r = self.f.cmd(t, 'balance_order', **b)
        self.assertEqual(r['balanceSizing']['borrowed'], '25')
        self.assertEqual(self.wallet(t, 'margin:ETH', field='held'), 45)
        self.assertEqual(self.wallet(t, 'margin:BTC'), 0)
        self.f.cmd(t, 'cancel_order', id=r['id'])
        self.assertEqual(self.wallet(t, 'margin:ETH'), 20)

    def test_perp_margin_and_fee_reserve_and_closeable_lots(self):
        t = self.account('开平仓比例', 30, wallet='futures')
        m = self.account('合约对手', 80, wallet='futures')
        self.f.cmd(
            self.admin,
            'set_trade_fees',
            venue='perp',
            symbol='SOL',
            makerPpm=1000,
            takerPpm=2000,
            expected='0',
            reason='比例手续费回归',
        )
        terms = self.terms(
            venue='perp', wallet='futures', symbol='SOL', price='100.01', leverage=3, percent=50
        )
        q = self.size(t, terms)

        def cost(quantity):
            margin = (quantity * D('100.01') / 3).quantize(D('.00000001'), rounding='ROUND_CEILING')
            fee_reserve = quantity / D('.0001') * D('.00002001')
            return margin + fee_reserve

        self.assertEqual(D(q['used']), cost(D(q['input'])))
        self.assertLessEqual(D(q['used']), 15)
        self.assertGreater(cost(D(q['input']) + D('.0001')), 15)
        self.order(m, 'sell', '.15', '100.01', sym='SOL', venue='perp', leverage=3)
        r = self.f.cmd(t, 'balance_order', **self.ticket(terms, q))
        self.assertEqual(r['filled'], '0.15')
        self.f.cmd(t, 'cancel_order', id=r['id'])
        with closing(sqlite3.connect(self.f.db)) as db:
            lot = db.execute(
                "SELECT id FROM contracts WHERE buyer=? AND state='open'", (self.me(t)['user']['id'],)
            ).fetchone()[0]
        close = {**terms, 'contract': lot, 'side': 'sell', 'intent': 'close', 'price': '105', 'percent': 50}
        before = self.size(t, close)
        self.assertEqual((before['asset'], before['available'], before['input']), ('SOL', '0.15', '0.075'))
        rest = self.order(
            t, 'sell', '.075', '105', sym='SOL', venue='perp', leverage=3, intent='close', contract=lot
        )
        self.f.cmd(t, 'balance_order', want=422, **self.ticket(close, before))
        now = self.size(t, close)
        self.assertEqual(now['input'], '0.0375')
        self.order(m, 'buy', '.06', '105', sym='SOL', venue='perp', leverage=3)
        result = self.f.cmd(t, 'balance_order', **self.ticket(close, now))
        self.assertEqual(result['balanceSizing']['used'], '0.0375')
        self.f.cmd(t, 'cancel_order', id=rest['id'])
