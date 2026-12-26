import test from 'node:test'
import assert from 'node:assert/strict'
import { refundCommand } from '../utils/c2cRefund.js'
import { operationTerms } from '../services/c2cOperations.js'

const now = Date.UTC(2026, 0, 1, 4, 30),
  earlier = now / 1000 - 60
const info = {
  open: true,
  order: 'original-id',
  review: '8',
  channel: 'alipay',
  purpose: 'full',
  orderFiat: '70',
  earliest: earlier,
  expected: { revision: 0, state: 'none' },
}
const form = {
  amount: '71.21',
  paidAmount: '71.21',
  paidReference: 'ｐａｉｄ－１',
  sentReference: 'out-2',
  evidence: '12',
  checked: true,
  time: '2026-01-01 12:30:00',
}
test('original refund requires separate transfers, whole cents and a Shanghai statement time', () => {
  const report = refundCommand(info, 'report', form, now)
  assert.equal(report.paidReference, 'PAID-1')
  assert.equal(report.sentAt, now / 1000)
  for (const override of [
    { amount: '71.201' },
    { amount: '71' },
    { paidReference: 'out-2' },
    { time: '2026-01-01 12:30:01' },
    { evidence: '0' },
    { checked: false },
  ])
    assert.throws(() => refundCommand(info, 'report', { ...form, ...override }, now))
  const terms = operationTerms(report)
  assert.equal(terms.action, 'refund_report')
  assert.equal(terms.review, '8')
  assert.doesNotMatch(JSON.stringify(terms), /PAID-1|OUT-2|71\.21/)
  assert.notEqual(
    operationTerms({ ...report, expected: { revision: 1, state: 'dismissed' } }).signature,
    terms.signature,
  )
})
test('after-sale refunds distinguish a lump sum overpayment from a second complete transfer', () => {
  const excess = { ...info, purpose: 'excess' }
  assert.equal(refundCommand(excess, 'report', { ...form, amount: '1.21' }, now).amount, '1.21')
  assert.throws(() => refundCommand(excess, 'report', form, now))
  const recorded = { ...excess, original: { amount: '70', received: earlier, reference: 'FIRST' } }
  assert.throws(() => refundCommand(recorded, 'report', { ...form, amount: '1.21' }, now))
  assert.equal(refundCommand(recorded, 'report', { ...form, basis: 'additional' }, now).basis, 'additional')
  assert.throws(() =>
    refundCommand(recorded, 'report', { ...form, paidReference: 'FIRST', basis: 'additional' }, now),
  )
})
test('buyer confirms from their own account or contests the actual version', () => {
  const waiting = {
    ...info,
    expected: { revision: 2, state: 'reported' },
    latest: { sentAt: earlier, amount: '71.21' },
  }
  const buyer = { ...form, receivedReference: 'IN-3' }
  assert.equal(refundCommand(waiting, 'confirm', buyer, now).receivedAt, now / 1000)
  assert.throws(() => refundCommand(waiting, 'confirm', { ...buyer, amount: '70' }, now))
  assert.throws(() => refundCommand(waiting, 'confirm', { ...buyer, time: '2026-01-01 12:28:59' }, now))
  assert.equal(refundCommand(waiting, 'contest', { reason: ' 查不到到账 ' }).reason, '查不到到账')
  assert.throws(() => refundCommand({ ...waiting, open: false }, 'confirm', buyer, now))
})
