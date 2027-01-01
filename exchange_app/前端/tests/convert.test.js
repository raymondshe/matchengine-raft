import test from 'node:test'
import assert from 'node:assert/strict'
import {
  acceptedQuote,
  validConvertIntent,
  checkConvertAck,
  limitMinimum,
  quantityText,
  quoteTimeLeft
} from '../utils/convert.js'

const owner = 'account'
const id = 'b06dd5b9-bbcc-4550-8567-a3d0276eefdc'
const planId = 'c1394ba0-7ee7-4410-9166-2288f991be23'
const pair = { from: 'USDT', to: 'ETH', payWallet: 'funding', receiveWallet: 'spot' }
const form = { pair, unit: 'from', amount: '20.00000000' }
const q = {
  id,
  owner,
  pair,
  unit: 'from',
  requested: '20',
  pay: '20',
  receive: '0.00999',
  fromPrice: '1',
  toPrice: '2000',
  fromMarkMs: 92345,
  toMarkMs: 92344,
  issuedMs: 92345,
  expiresMs: 102345,
  spreadBps: 10,
  proof: 'b2JqZWN0.' + 'x'.repeat(43)
}

test('exchange amounts retain eight fractional digits and never round the authorized minimum down', () => {
  for (const x of ['.00000001', '1', '1000000000']) assert.equal(quantityText(x), true)
  for (const x of ['', '-1', '0', '1.000000001', '1e6', '1000000000.00000001', NaN])
    assert.equal(quantityText(x), false)
  assert.equal(limitMinimum('999999999.99999999', '0.00000001'), '10')
  assert.equal(limitMinimum('999999999.99999999', '0.99999999'), '999999990')
  assert.equal(limitMinimum('1000000000', '2'), '')
  assert.equal(limitMinimum('0.00000001', '0.00000001'), '0.00000001')
})

test('preview checks pair, owner, submitted side, reference ages and the independently rounded price', () => {
  assert.equal(acceptedQuote(q, owner, form), true)
  for (const patch of [
    { owner: 'other' },
    { unit: 'to' },
    { pair: { ...pair, receiveWallet: 'funding' } },
    { pay: '19' },
    { receive: '0.00998999' },
    { issuedMs: q.issuedMs - 1 },
    { fromPrice: '2' },
    { toMarkMs: 1 },
    { toMarkMs: q.issuedMs + 1 },
    { expiresMs: String(q.expiresMs) },
    { spreadBps: -1 },
    { proof: 'x' },
    { id: 'fake' }
  ]) {
    assert.equal(acceptedQuote({ ...q, ...patch }, owner, form), false)
  }
  const output = { ...q, unit: 'to', requested: '0.00000001', pay: '0.00002003', receive: '0.00000001' }
  const outForm = { ...form, amount: output.requested, unit: 'to' }
  assert.equal(acceptedQuote(output, owner, outForm), true)
  assert.equal(acceptedQuote({ ...output, pay: '0.00002002' }, owner, outForm), false)
})

test('expiration uses duration since the request started including transport delay', () => {
  assert.equal(quoteTimeLeft(q, 1000, 6000), 5000)
  assert.equal(quoteTimeLeft(q, 1000, 11000), 0)
  assert.equal(quoteTimeLeft(q, 1000, 999), 0)
  assert.equal(quoteTimeLeft(q, 1000, Infinity), 0)
  assert.equal(
    quoteTimeLeft(
      { ...q, issuedMs: q.issuedMs + 7 * 86400000, expiresMs: q.expiresMs + 7 * 86400000 },
      1000,
      4900
    ),
    6100
  )
})

test('lost response accepts only the exact authorized receipt or plan revision', () => {
  const fill = {
    id: planId,
    quote: id,
    owner,
    mode: 'instant',
    state: 'filled',
    pair,
    pay: q.pay,
    receive: q.receive,
    atMs: q.issuedMs + 2
  }
  const original = { owner, body: { kind: 'convert_accept', quote: id }, quote: q }
  assert.equal(checkConvertAck(fill, original), true)
  for (const patch of [
    { owner: 'other' },
    { pay: '200' },
    { quote: planId },
    { mode: 'recurring' },
    { pair: { ...pair, from: 'BTC' } }
  ])
    assert.equal(checkConvertAck({ ...fill, ...patch }, original), false)
  const plan = {
    id: planId,
    owner,
    pair,
    quantity: '20',
    minimum: '.009',
    mode: 'limit',
    revision: '1',
    state: 'active',
    createdMs: 10,
    dueMs: 86400010,
    expiresMs: 86400010
  }
  const create = {
    owner,
    body: { kind: 'convert_plan', mode: 'limit', pair, quantity: '20', minimum: '.0090', days: 1 }
  }
  assert.equal(checkConvertAck(plan, create), true)
  assert.equal(checkConvertAck({ ...plan, expiresMs: plan.expiresMs + 1 }, create), false)
  const cancel = { owner, body: { kind: 'convert_cancel', plan: planId, revision: '1' } }
  assert.equal(checkConvertAck({ ...plan, revision: '2', state: 'cancelled' }, cancel), true)
  assert.equal(checkConvertAck({ ...plan, revision: '3', state: 'cancelled' }, cancel), false)
  const recurring = { ...plan, mode: 'recurring', cadence: 'week', first: 'now' }
  const recurringBody = {
    owner,
    body: { kind: 'convert_plan', mode: 'recurring', pair, quantity: '20', cadence: 'week', first: 'now' }
  }
  assert.equal(checkConvertAck(recurring, recurringBody), true)
  assert.equal(checkConvertAck({ ...recurring, first: 'next' }, recurringBody), false)
})

test('recovered requests remain restricted to the original customer conversion operation', () => {
  assert.equal(validConvertIntent({ kind: 'convert_accept', quote: id, proof: q.proof }), true)
  assert.equal(validConvertIntent({ kind: 'convert_accept', quote: id, proof: 'bad' }), false)
  assert.equal(
    validConvertIntent({ kind: 'convert_inventory', direction: 'add', asset: 'ETH', quantity: '1' }),
    false
  )
  assert.equal(validConvertIntent({ kind: 'transfer', quantity: '1' }), false)
  assert.equal(
    validConvertIntent({
      kind: 'convert_plan',
      mode: 'limit',
      pair,
      quantity: '2',
      minimum: '.001',
      days: 2
    }),
    false
  )
  assert.equal(
    validConvertIntent({
      kind: 'convert_plan',
      mode: 'recurring',
      pair,
      quantity: '2',
      cadence: 'month',
      first: 'now'
    }),
    true
  )
  assert.equal(validConvertIntent({ kind: 'convert_cancel', plan: planId, revision: '0' }), false)
  assert.equal(validConvertIntent({ kind: 'convert_resume', plan: planId, revision: '2' }), true)
})
