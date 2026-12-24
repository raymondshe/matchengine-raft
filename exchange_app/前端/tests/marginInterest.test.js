import test from 'node:test'
import assert from 'node:assert/strict'
import { validInterest } from '../utils/marginInterest.js'
import { matchesRepayment, repaymentAnchor } from '../utils/walletJournal.js'
import { validPreview, validReceipt } from '../utils/walletRepay.js'
import { receiptFromRoute, receiptQuantity } from '../utils/support.js'
const owner = 'owner',
  symbol = 'ETH',
  asset = 'USDT'
const id = '7d28d05e-7d5e-485c-b8e6-a9122f70c169',
  batch = id.replace(/69$/, '70')
const line = {
  symbol,
  asset,
  id,
  seq: '9007199254740993',
  source: 'wallet_repay',
  state: 'repay',
  amount: '1',
  principalPart: '0',
  principalAfter: '100',
  opening: '0',
  before: '0.7',
  accrued: '0.3',
  paid: '1',
  after: '0',
  order: null,
  movement: '732',
  batch,
  created: 1700000000
}
const opening = {
  ...line,
  id: 'd'.repeat(32),
  source: 'migration',
  state: 'opening',
  seq: '9007199254740992',
  created: 1699990000,
  amount: '100.7',
  principalPart: '100',
  before: '0',
  accrued: '0',
  paid: '0',
  after: '0.7',
  opening: '0.7',
  movement: null,
  batch: null
}
const summary = {
  principal: '100',
  opening: '0.7',
  accrued: '0.30000019',
  paid: '1',
  due: '0.00000019',
  booked: '0.3',
  pending: '0.00000019',
  next24h: '0.01643835',
  annualPercent: 6,
  asOf: 1700000001,
  updated: 1700000000,
  count: 2
}
const page = { owner, symbol, asset, items: [line, opening], next: null, summary }
const valid = (p) => validInterest(p, owner, symbol, asset)
test('期初不算新增，合计含未入账利息，凭证和跨页查询保持币种隔离', () => {
  assert.ok(valid(page))
  assert.ok(valid({ ...page, items: [line], next: line.seq }))
  const p = { ...page, items: [opening] }
  assert.ok(validInterest(p, owner, symbol, asset, opening.id))
  assert.ok(validInterest(p, owner, symbol, asset, '', line.seq))
  assert.equal(validInterest(p, owner, symbol, asset, '', opening.seq), false)
  assert.equal(validInterest(p, owner, symbol, asset, line.id), false)
  assert.equal(valid({ ...page, owner: 'another' }), false)
  assert.equal(valid({ ...page, items: [opening, line] }), false)
  assert.equal(valid({ ...page, items: [line, line] }), false)
  for (const bad of [
    { due: '0' },
    { pending: '0' },
    { principal: '99' },
    { annualPercent: 7 },
    { paid: '1.000000001' },
    { next24h: '0.02' }
  ])
    assert.equal(valid({ ...page, summary: { ...summary, ...bad } }), false)
  for (const bad of [
    { batch: null },
    { movement: null },
    { before: '0.6' },
    { asset: 'BTC' },
    { accrued: '1.0' },
    { seq: 9007199254740992 },
    { opening: '0.2' }
  ])
    assert.equal(valid({ ...page, items: [{ ...line, ...bad }, opening] }), false)
})
test('逐仓凭证只打开对应钱包、资产、借还方向、流水号及业务编号', () => {
  for (const type of ['borrow', 'repay']) {
    const anchor = repaymentAnchor('732', type + '-' + id, 'margin:ETH', 'USDT')
    assert.equal(anchor.before, '733')
    const entry = {
      wallet: 'margin:ETH',
      asset: 'USDT',
      reason: type === 'borrow' ? '逐仓借款' : '逐仓还款',
      seq: '732',
      ref: id,
      repayment_batch: batch
    }
    assert.ok(matchesRepayment({ items: [entry] }, anchor))
    for (const bad of [
      { ref: batch },
      { wallet: 'spot' },
      { asset: 'ETH' },
      { seq: '733' },
      { reason: '普通划转' }
    ])
      assert.equal(matchesRepayment({ items: [{ ...entry, ...bad }] }, anchor), false)
    assert.equal(repaymentAnchor('732', type + '-' + id, 'margin:BTC', 'ETH'), null)
  }
  assert.deepEqual(receiptFromRoute({ receiptType: 'margin_interest', reference: id }), {
    type: 'margin_interest',
    id
  })
  assert.equal(
    receiptQuantity({ ...line, wallet: 'margin:ETH', key: { type: 'margin_interest' } }),
    'ETH 逐仓 · 1 USDT'
  )
})
test('仅还利息逐笔核对金额、增量上限与本金留存，拒绝切换全还', () => {
  const quotedMs = 1700000000100,
    sources = ['margin'],
    spec = { sources, items: [{ symbol, asset, amount: 'interest' }] }
  const limit = '1.00001142',
    wallet = 'margin:ETH'
  const row = {
    symbol,
    asset,
    amount: '1',
    principal: '100',
    interest: '1',
    interestCap: limit,
    limit,
    shortfall: '0',
    draws: [{ wallet, free: '200', amount: '1', limit }]
  }
  const terms = {
    id: batch,
    owner,
    spec,
    quotedMs,
    expiresMs: quotedMs + 60000,
    revision: 'a'.repeat(64),
    covered: true,
    rows: [row]
  }
  const q = { terms, stamp: 'b'.repeat(64), serverMs: quotedMs + 10 }
  assert.ok(validPreview(q, owner, spec))
  for (const bad of [{ amount: '101' }, { limit: '101.00001142' }, { interest: '0' }, { interestCap: '1.2' }])
    assert.equal(validPreview({ ...q, terms: { ...terms, rows: [{ ...row, ...bad }] } }, owner, spec), false)
  const paid = '1.00000019',
    payment = {
      symbol,
      asset,
      target: 'interest',
      principal: '0',
      interest: paid,
      principalAfter: '100',
      interestAfter: '0',
      paid,
      limit,
      parts: [{ wallet, amount: paid, limit, debit: null, credit: null }],
      repayment: id,
      movement: '732'
    }
  const receipt = {
    id: batch,
    owner,
    sources,
    seq: '8',
    quotedMs,
    atMs: quotedMs + 1000,
    items: [payment],
    cleared: 0
  }
  assert.ok(validReceipt(receipt, owner, terms))
  assert.ok(validReceipt(receipt, owner))
  for (const bad of [
    { target: 'all' },
    { principalAfter: '99' },
    { principal: '0.00000001', interest: '1.00000018' },
    { interestAfter: '0.001' }
  ])
    assert.equal(validReceipt({ ...receipt, items: [{ ...payment, ...bad }] }, owner, terms), false)
})
