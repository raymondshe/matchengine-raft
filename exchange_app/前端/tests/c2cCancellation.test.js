import test from 'node:test'
import assert from 'node:assert/strict'
import { cancelOutcome, validCancelQuote, validCancelId } from '../utils/c2cCancellation.js'

const order = { id: 'order-1', quantity: '0.00000003', fiat: '7.13', deadline: 1800000090 }
const quote = {
  owner: 'buyer', order: order.id, quantity: order.quantity, fiat: order.fiat,
  serverTime: 1800000001000, deadline: order.deadline * 1000, responseMs: 600000,
  silent: false, taker: true, quota: { owner: 'buyer', buyer: 0, seller: 2, limit: 3 }
}

test('the cancellation form binds a live quote to account, exact quantities and displayed order deadline', () => {
  assert.equal(validCancelQuote(quote, 'buyer', order), true)
  for (const amendment of [
    { owner: 'foreign' }, { order: 'another' }, { quantity: '0.00000002' }, { fiat: 7.13 },
    { serverTime: quote.deadline }, { deadline: quote.deadline + 1000 }, { silent: null },
    { taker: 1 }, { responseMs: 0 }, { quota: { ...quote.quota, limit: 0 } },
    { quota: { ...quote.quota, buyer: -1 } }, { quota: { ...quote.quota, owner: 'other' } }
  ]) assert.ok(!validCancelQuote({ ...quote, ...amendment }, 'buyer', order))
  for (const value of ['0', '0.00', '-1', '1e2', '0.000000001', 1]) {
    assert.ok(!validCancelQuote({ ...quote, quantity: value }, 'buyer', { ...order, quantity: value }))
  }
  assert.ok(!validCancelQuote(null, '', order))
  assert.ok(!validCancelQuote(quote, 'buyer', null))
})

test('only a qualifying order-chat reply window can bypass seller confirmation', () => {
  assert.equal(cancelOutcome('seller_silent', quote), 'waiting')
  assert.equal(cancelOutcome('seller_silent', { ...quote, silent: true }), 'unanswered')
  assert.equal(cancelOutcome('seller_requested', { ...quote, silent: true }), 'waiting')
  assert.equal(cancelOutcome('seller_details', quote), 'waiting')
  assert.equal(cancelOutcome('buyer_changed', quote), 'direct')
  assert.equal(cancelOutcome('buyer_payment', quote), 'direct')
  for (const key of ['buyer_cancel', 'seller', 'constructor', '']) assert.equal(cancelOutcome(key, quote), '')
  assert.equal(cancelOutcome('seller_requested', null), '')
})

test('request identifiers survive the JavaScript precision boundary and respect the database key range', () => {
  for (const key of ['1','9007199254740993','9223372036854775807']) assert.equal(validCancelId(key), true)
  for (const key of [1, null, '0', '01', '1.0', '9223372036854775808', '10000000000000000000']) assert.equal(validCancelId(key), false)
})
