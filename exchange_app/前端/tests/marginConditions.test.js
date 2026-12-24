import test from 'node:test'
import assert from 'node:assert/strict'
import {
  conditionCredit,
  creditDraft,
  matchesMarginCondition,
  validCreditEvent,
  validFillRepayments
} from '../utils/marginConditions.js'
import { newCondition, followUpTerms } from '../utils/spotConditions.js'

const ticket = { reserved: '210', asset: 'USDT' }
const account = {
  fresh: true,
  assets: { USDT: { maxBorrow: '180', interest: '0' }, ETH: { maxBorrow: '.1', interest: '0' } }
}
const scope = { available: '30', account }
const draft = (effect, maxBorrow = '') => ({ ...creditDraft(), effect, maxBorrow })
const body = {
  wallet: 'margin',
  symbol: 'ETH',
  side: 'buy',
  quantity: '.1',
  takeProfit: { price: '1950' },
  stopLoss: { price: '2100' },
  sideEffectType: 'AUTO_BORROW_REPAY',
  maxBorrow: '180',
  autoRepayAtCancel: true
}
const credit = {
  sideEffectType: 'AUTO_BORROW_REPAY',
  plan: 'group',
  asset: 'USDT',
  initialReserve: '210',
  borrowed: '180',
  borrowReserve: '180',
  openPrincipal: '180',
  borrowReference: 'loan',
  maxBorrow: '180',
  autoRepayAtCancel: true
}
const ack = {
  id: 'group',
  state: 'armed',
  asset: 'USDT',
  reserved: '210',
  replaces: null,
  marginCredit: credit
}

test('the maximum leg is financed once within a quoted cap, for either currency and both borrowing modes', () => {
  for (const mode of ['MARGIN_BUY', 'AUTO_BORROW_REPAY']) {
    assert.deepEqual(conditionCredit(ticket, draft(mode), scope), {
      body: { sideEffectType: mode, maxBorrow: '180', autoRepayAtCancel: true },
      needed: '180',
      refunded: '0',
      repaid: '0'
    })
    assert.throws(() => conditionCredit(ticket, draft(mode, '179.99999999'), scope), /上限/)
    const sell = conditionCredit({ asset: 'ETH', reserved: '.1' }, draft(mode, '.10000000'), {
      available: '.00000001',
      account
    })
    assert.deepEqual([sell.needed, sell.body.maxBorrow], ['0.09999999', '0.1'])
    for (const bad of ['-.1', '1e3', '.123456789', null])
      assert.throws(() => conditionCredit(ticket, draft(mode, bad), scope))
  }
  for (const effect of ['NO_SIDE_EFFECT', 'AUTO_REPAY']) {
    assert.throws(() => conditionCredit(ticket, draft(effect), scope), /余额不足/)
    assert.deepEqual(conditionCredit(ticket, draft(effect), { available: '210' }).body, {
      sideEffectType: effect
    })
  }
  assert.equal(conditionCredit(ticket, draft('MARGIN_BUY', '0'), { available: '210' }).body.maxBorrow, '0')
  assert.throws(
    () =>
      conditionCredit(ticket, draft('MARGIN_BUY'), {
        available: '30',
        account: { ...account, fresh: false }
      }),
    /标记价/
  )
})
test('replacement releases the old funding after its own outstanding principal and interest only', () => {
  const original = { reserved: '210', marginCredit: { ...credit, openPrincipal: '45' } }
  const ctx = {
    original,
    available: '0',
    account: { fresh: true, assets: { USDT: { interest: '.00000003', maxBorrow: '0' } } }
  }
  const recalculated = conditionCredit(ticket, draft('MARGIN_BUY'), ctx)
  assert.deepEqual(
    [recalculated.refunded, recalculated.repaid, recalculated.needed],
    ['164.99999997', '45.00000003', '45.00000003']
  )
  original.marginCredit.openPrincipal = '0'
  assert.equal(conditionCredit(ticket, draft('NO_SIDE_EFFECT'), ctx).refunded, '210')
  original.marginCredit = { ...credit, autoRepayAtCancel: false }
  assert.equal(conditionCredit(ticket, draft('MARGIN_BUY'), ctx).repaid, '0')
})
test('a recovered placement must match the approved amount, funding policy, cap and original group', () => {
  assert.equal(matchesMarginCondition(ack, body), true)
  for (const patch of [
    { plan: 'another' },
    { autoRepayAtCancel: false },
    { asset: 'ETH' },
    { maxBorrow: '181' },
    { borrowReference: null },
    { borrowed: '181' },
    { openPrincipal: '0' }
  ])
    assert.equal(matchesMarginCondition({ ...ack, marginCredit: { ...credit, ...patch } }, body), false)
  assert.equal(matchesMarginCondition({ ...ack, replaces: 'other' }, body), false)
  assert.equal(matchesMarginCondition({ ...ack, state: 'working' }, body), false)
  assert.equal(matchesMarginCondition(ack, { ...body, quantity: '.2' }), false)
  assert.equal(matchesMarginCondition(ack, { ...body, sideEffectType: 'NO_SIDE_EFFECT' }), false)
})
test('pending fixed and net instructions bind the opposite spending currency and defer the balance check', () => {
  const order = {
    venue: 'spot',
    type: 'limit',
    wallet: 'margin',
    symbol: 'ETH',
    side: 'buy',
    quantity: '.05',
    price: '2000'
  }
  const d = newCondition()
  d.quantity = '.08'
  d.takeProfit.price = '2200'
  d.stopLoss.trigger = '1900'
  d.stopLoss.price = '1850'
  assert.equal(followUpTerms(order, d, 'fixed', draft('MARGIN_BUY')).maxBorrow, '0.08')
  assert.equal(followUpTerms(order, d, 'net', draft('MARGIN_BUY')).maxBorrow, '0.05')
  assert.equal(followUpTerms(order, d, 'fixed', draft('AUTO_BORROW_REPAY', '0')).maxBorrow, '0')
  assert.ok(!('maxBorrow' in followUpTerms({ ...order, wallet: 'spot' }, d, 'net', draft('MARGIN_BUY'))))
  assert.throws(() =>
    followUpTerms({ ...order, sideEffectType: 'AUTO_REPAY' }, d, 'net', draft('MARGIN_BUY'))
  )
})
const event = {
  id: 'loan-payment',
  seq: '9',
  action: 'repay',
  source: 'fill',
  asset: 'ETH',
  order: 'order',
  amount: '.03996',
  principal: '.035',
  interest: '.00496',
  plan: 'group',
  allocatedPrincipal: null,
  fill: { seq: '14', price: '2035', quantity: '.04', atMs: 1795300000001 }
}
test('borrower history accepts external allocated repayments and requires the actual print for a fill', () => {
  assert.ok(validCreditEvent(event, 'group'))
  assert.ok(validCreditEvent({ ...event, plan: null, allocatedPrincipal: '.01' }, 'group'))
  for (const patch of [
    { fill: null },
    { fill: { ...event.fill, atMs: 0 } },
    { plan: 'foreign' },
    { allocatedPrincipal: '.03500001' },
    { action: 'borrow' },
    { source: 'manual' }
  ])
    assert.equal(validCreditEvent({ ...event, ...patch }, 'group'), false)
  assert.ok(
    validCreditEvent(
      { ...event, source: 'manual', plan: null, allocatedPrincipal: '.001', fill: null, order: null },
      'group'
    )
  )
})
test('chart repayment agrees with this side, original currency, actual fees and unique receipts', () => {
  const order = { wallet: 'margin:ETH', side: 'buy' }
  const row = {
    id: 'repayment',
    source: 'fill',
    amount: '.03996',
    principal: '.035',
    interest: '.00496',
    asset: 'ETH'
  }
  const fill = {
    quantity: '.04',
    amount: '81.4',
    commission: { asset: 'ETH', paid: '.00004' },
    marginRepayments: [row]
  }
  assert.ok(validFillRepayments(fill, order))
  for (const patch of [
    { amount: '.04', interest: '.005' },
    { asset: 'USDT' },
    { interest: '.002' },
    { source: 'manual' }
  ])
    assert.equal(validFillRepayments({ ...fill, marginRepayments: [{ ...row, ...patch }] }, order), false)
  assert.equal(validFillRepayments({ ...fill, marginRepayments: [row, row] }, order), false)
  assert.ok(
    validFillRepayments(
      {
        ...fill,
        marginRepayments: [
          row,
          {
            id: 'improve',
            source: 'price_improvement',
            asset: 'USDT',
            amount: '1',
            principal: '1',
            interest: '0'
          }
        ]
      },
      order
    )
  )
  assert.equal(validFillRepayments(fill, { wallet: 'spot', side: 'buy' }), false)
})
