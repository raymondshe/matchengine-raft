import test from 'node:test'
import assert from 'node:assert/strict'
import { icebergPlan, splitPeak, validIceberg, addIceberg } from '../utils/iceberg.js'
import { matchesTradingAck, isTradingRequest, tradeIntentKey } from '../utils/tradingRequests.js'
import { requestedSlots } from '../utils/orderLimits.js'
import { quantityStep } from '../utils/venueMarkets.js'
import Decimal from 'decimal.js'
const base = {
  kind: 'order',
  type: 'limit',
  timeInForce: 'GTC',
  venue: 'spot',
  wallet: 'spot',
  intent: 'open',
  side: 'buy',
  quantity: '0.235',
  price: '2000',
  symbol: 'ETH'
}
const body = addIceberg(base, '.05000', 10)
const v = { icebergQty: '0.05', parts: 5, part: 3, hiddenQty: '0.085', visibleQty: '0.025' }
const ack = {
  id: 'signed',
  state: 'open',
  timeInForce: 'GTC',
  filled: '0.125',
  preventedQuantity: '0',
  remaining: '0.11',
  iceberg: v
}
const step = {
  atMs: 1855991234123,
  fill: '1',
  part: 2,
  remaining: '0.185',
  visibleQty: '0.05',
  prevention: null
}
const next = { ...step, part: 3, remaining: '0.135', fill: '2' }
test('reserve is for the total, a shorter tail is valid, and the order uses a single slot', () => {
  assert.deepEqual(icebergPlan('ETH', '0.235', '2000', '0.05'), {
    icebergQty: '0.05',
    cash: '470',
    parts: 5,
    tail: '0.035',
    hidden: '0.185'
  })
  assert.equal(icebergPlan('ETH', '0.0151', '1000', '0.005').tail, '0.0001')
  assert.deepEqual(requestedSlots(body), { orders: 1, algo: 0, lists: 0 })
  assert.equal(base.kind, 'order')
  assert.equal(body.icebergQty, '0.05')
  assert.equal(body.kind, 'iceberg_order')
  assert.ok(isTradingRequest(body))
  assert.notEqual(tradeIntentKey(body), tradeIntentKey(base))
  assert.notEqual(tradeIntentKey(body), tradeIntentKey({ ...body, icebergQty: '0.06' }))
})
test('rounds display upward by the base step and advertises only feasible preset counts', () => {
  for (const symbol of ['BTC', 'ETH', 'BNB', 'SOL']) {
    for (const n of [2, 5, 10]) {
      const peak = splitPeak(symbol, '1.001', '2000', n)
      assert.ok(new Decimal(peak).mod(quantityStep('spot', symbol)).isZero())
      const p = icebergPlan(symbol, '1.001', '2000', peak)
      assert.equal(p.parts, n)
      assert.equal(
        new Decimal(peak)
          .mul(n - 1)
          .plus(p.tail)
          .toString(),
        '1.001'
      )
    }
  }
  assert.equal(splitPeak('ETH', '0.01', '2000', 5), '')
  assert.equal(splitPeak('BTC', '0.0001', '50000', 10), '')
  assert.equal(splitPeak('ETH', '2', '1000', 4), '')
})
test('incompatible market, time in force and untrusted step or amount fail closed', () => {
  for (const patch of [
    { type: 'market' },
    { venue: 'perp' },
    { timeInForce: 'IOC' },
    { timeInForce: 'FOK' },
    { intent: 'close' },
    { pegPriceType: 'PRIMARY_PEG' },
    { followUp: {} },
    { symbol: 'XLAN' },
    { quantity: '0.23500001' },
    { price: '2000.001' }
  ]) {
    assert.throws(() => addIceberg({ ...base, ...patch }, '0.05', 10))
  }
  for (const x of [
    '0',
    '',
    '-1',
    '.02',
    '.24',
    '.235',
    '0.02501',
    '5e-2',
    null,
    'NaN',
    'Infinity',
    '0.123456789'
  ])
    assert.throws(() => addIceberg(base, x, 10))
  assert.throws(() => addIceberg(base, '0.05', 11))
})
test('acknowledgement cannot silently fall back to an ordinary order or change hidden quantity', () => {
  assert.ok(matchesTradingAck(body, ack))
  assert.ok(
    matchesTradingAck(
      { ...body, wallet: 'margin', timeInForce: undefined, type: 'limit_maker' },
      { ...ack, timeInForce: 'POST_ONLY' }
    )
  )
  for (const patch of [
    { icebergQty: '0.050' },
    { part: 2 },
    { parts: 4 },
    { hiddenQty: '0.084' },
    { visibleQty: '0.02' }
  ])
    assert.ok(!matchesTradingAck(body, { ...ack, iceberg: { ...v, ...patch } }))
  assert.ok(!matchesTradingAck(base, ack))
  assert.ok(!matchesTradingAck(body, { ...ack, iceberg: undefined }))
  assert.ok(!matchesTradingAck(body, { ...ack, timeInForce: 'IOC' }))
})
test('a terminal order never exposes a live amount even when partially cancelled', () => {
  for (const state of ['cancelled', 'expired_in_match']) {
    assert.ok(validIceberg(body, { ...ack, state, iceberg: { ...v, hiddenQty: '0', visibleQty: '0' } }))
    assert.ok(!validIceberg(body, { ...ack, state }))
  }
  assert.ok(
    validIceberg(body, {
      ...ack,
      remaining: '0',
      filled: '0.235',
      state: 'filled',
      iceberg: { ...v, part: 5, hiddenQty: '0', visibleQty: '0' }
    })
  )
})
test('a missing, doubled or misattributed refill is rejected, prevention can skip two portions', () => {
  const read = (refills) => validIceberg(body, { ...ack, iceberg: { ...v, refills } })
  assert.ok(read([step, next]))
  assert.ok(
    read([{ ...next, remaining: '0.115', visibleQty: '0.03', fill: null, prevention: '9007199254740999' }])
  )
  for (const invalid of [
    [],
    [step],
    [next],
    [step, step],
    [step, { ...next, prevention: '4' }],
    [step, { ...next, fill: 2 }],
    [step, { ...next, visibleQty: '0.04' }],
    [step, { ...next, remaining: '0.1351' }]
  ])
    assert.ok(!read(invalid))
})
