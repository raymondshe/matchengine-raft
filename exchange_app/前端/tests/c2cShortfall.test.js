import test from 'node:test'
import assert from 'node:assert/strict'
import {
  shortCommand,
  shortAck,
  validShortfall,
  shortPayment,
  validReleaseAmounts,
} from '../utils/c2cShortfall.js'
import { refundCommand } from '../utils/c2cRefund.js'
import { operationTerms } from '../services/c2cOperations.js'
const info = {
  review: '23',
  order: 'order',
  phase: 'escrow',
  open: true,
  channel: 'alipay',
  fiat: '70.21',
  earliest: 1767225600,
  check: null,
  original: null,
  sent: null,
  confirmed: null,
  latest: null,
  outstanding: null,
  refundActive: false,
  restricted: false,
  alreadySettled: false,
}
const first = { state: 'reported', revision: 1, amount: '40.12', reference: 'FIRST-13', evidence: '3' }
const recorded = {
  ...info,
  check: { revision: 1, state: 'reported' },
  original: first,
  latest: first,
  outstanding: '30.09',
}
const form = {
  checked: true,
  reference: ' ｆｉｒｓｔ-13 ',
  evidence: '3',
  amount: '40.12',
  time: '2026-01-01 12:01:02',
}
const now = Date.parse('2026-01-01T04:01:05Z')

test('short payment journal stores the version and fingerprint without bank evidence', () => {
  const cmd = shortCommand(info, 'report', form, now)
  assert.equal(cmd.reference, 'FIRST-13')
  const terms = operationTerms(cmd)
  assert.deepEqual(
    [terms.action, terms.target, terms.revision, terms.review],
    ['short_report', 'order', 0, '23'],
  )
  for (const value of [cmd.reference, form.time, '"evidence"', '"amount"'])
    assert.ok(!JSON.stringify(terms).includes(value))
  const ack = {
    id: 'order',
    owner: 'seller',
    review: '23',
    event: '9',
    revision: 1,
    round: 1,
    state: 'reported',
    commitment: 'a'.repeat(64),
  }
  assert.ok(shortAck(ack, terms, 'seller'))
  assert.equal(shortAck({ ...ack, revision: 2 }, terms, 'seller'), false)
  assert.equal(shortAck(ack, terms, 'buyer'), false)
  assert.throws(() => shortCommand(info, 'report', { ...form, amount: '70.21' }, now))
})
test('exact cents, account, payment channel and accepted revision bind the original instructions', () => {
  assert.ok(validShortfall(recorded, 'order', '23'))
  assert.equal(validShortfall({ ...recorded, outstanding: '30.08' }, 'order', '23'), false)
  assert.equal(shortCommand(recorded, 'accept', { checked: true }).amount, '30.09')
  const accepted = {
    ...recorded,
    check: { revision: 2, state: 'accepted' },
    latest: { revision: 2, state: 'accepted' },
  }
  const payment = {
    order: 'order',
    review: '23',
    revision: 2,
    owner: 'buyer',
    channel: 'alipay',
    amount: '30.09',
    instructions: '测试收款',
    serverNow: now,
    payee: { channel: 'alipay', hasQr: true },
    qr: { mime: 'image/png', base64: 'AQ==' },
  }
  assert.ok(shortPayment(payment, accepted, 'buyer'))
  for (const change of [
    { owner: 'seller' },
    { revision: 1 },
    { amount: '40.12' },
    { channel: 'bank' },
    { qr: { mime: 'image/svg+xml', base64: 'x' } },
  ])
    assert.equal(shortPayment({ ...payment, ...change }, accepted, 'buyer'), false)
  assert.throws(() => shortCommand(accepted, 'sent', { ...form, amount: '30.0901' }, now))
})
test('release code and refund instructions are bound to both independently confirmed credits', () => {
  const source = { review: '23', revision: 4, original: '40.12', supplement: '30.09' }
  assert.ok(validReleaseAmounts(source, { fiat: '70.21' }))
  assert.equal(validReleaseAmounts({ ...source, supplement: '30.08' }, { fiat: '70.21' }), false)
  const paired = { ...source, firstReference: 'FIRST-13', secondReference: 'TOP-14', received: info.earliest }
  const refund = {
    open: true,
    order: 'order',
    review: '24',
    channel: 'alipay',
    purpose: 'full',
    earliest: info.earliest,
    orderFiat: '70.21',
    expected: { revision: 0, state: 'none' },
    paired,
  }
  const f = {
    ...form,
    amount: '70.21',
    paidAmount: '70.21',
    paidReference: 'FIRST-13',
    sentReference: 'RETURN-15',
    basis: 'combined',
  }
  assert.deepEqual(refundCommand(refund, 'report', f, now).shortfallSource, source)
  assert.throws(() => refundCommand(refund, 'report', { ...f, paidAmount: '40.12', amount: '40.12' }, now))
  assert.throws(() => refundCommand(refund, 'report', { ...f, sentReference: 'TOP-14' }, now))
  assert.throws(() =>
    refundCommand(
      { ...refund, purpose: 'excess' },
      'report',
      { ...f, basis: 'additional', paidReference: 'TOP-14' },
      now,
    ),
  )
})

test('a third transfer after escrow has already been returned uses its own full refund and references', () => {
  const paired = {
    review: '26',
    revision: 4,
    original: '40.12',
    supplement: '30.09',
    firstReference: 'FIRST-13',
    secondReference: 'TOP-14',
    received: info.earliest,
    refundBasis: 'additional',
  }
  const resolved = {
    open: true,
    review: '28',
    order: 'order',
    channel: 'bank',
    earliest: info.earliest,
    orderFiat: '70.21',
    purpose: 'full',
    expected: { revision: 0, state: 'none' },
    paired,
  }
  const extra = {
    ...form,
    amount: '3',
    paidAmount: '3',
    basis: 'additional',
    paidReference: 'EXTRA-1',
    sentReference: 'RETURN-3',
  }
  assert.equal(refundCommand(resolved, 'report', extra, now).basis, 'additional')
  assert.throws(() =>
    refundCommand(resolved, 'report', { ...extra, paidReference: paired.secondReference }, now),
  )
  assert.throws(() =>
    refundCommand(
      resolved,
      'report',
      {
        ...extra,
        basis: 'combined',
        amount: '70.21',
        paidAmount: '70.21',
        paidReference: paired.firstReference,
      },
      now,
    ),
  )
})
