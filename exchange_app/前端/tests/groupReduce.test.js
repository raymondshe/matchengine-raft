import assert from 'node:assert/strict'
import test from 'node:test'
import {
  estimate,
  validGroups,
  validPreview,
  validTerms,
  validReduction,
  validPage,
  reduceCommand
} from '../utils/groupReduce.js'
import { receiptFromRoute, receiptQuantity } from '../utils/support.js'
const id = (i) => '00000000-0000-4000-8000-' + String(i).padStart(12, '0')
const owner = id(1),
  ts = 1797102300000
const group = {
  symbol: 'SOL',
  direction: 'long',
  positions: 2,
  quantity: '3.2',
  locked: '0.2',
  available: '3',
  average: '100',
  margin: '32',
  mark: '100',
  observedMs: ts,
  step: '0.0001',
  pnl: '0',
  risk: false
}
const req = { symbol: 'SOL', direction: 'long', allocation: 'proportional', bandBps: 100, percent: 50 }
const fee = {
  waived: '0',
  bnbFee: '0',
  vipUsdt: '0',
  vipBnb: '0',
  xlanRefund: '0',
  levels: 'c'.repeat(64),
  best: '100',
  worst: '100',
  average: '100',
  pnl: '0'
}
const line = { opened: ts / 1000, leverage: 10, stops: 0, guard: 'off', entry: '100' }
const terms = {
  id: id(2),
  owner,
  request: req,
  size: '3.2',
  available: '3',
  quantity: '1.5',
  remaining: '1.7',
  positions: 2,
  mark: '100',
  low: '99',
  high: '101',
  price: '99',
  quotedMs: ts,
  expiresMs: ts + 45000,
  observedMs: ts - 50,
  revision: 'a'.repeat(64),
  feeRevision: '1',
  takerPpm: 1000,
  freeBefore: '1958',
  heldBefore: '42',
  freeAfter: '1972.85',
  heldAfter: '27',
  net: '14.85',
  lines: [
    {
      ...line,
      contract: id(3),
      size: '1',
      available: '0.8',
      quantity: '0.4',
      remaining: '0.6',
      marginBefore: '10',
      close: { ...fee, count: 1, quote: '40', margin: '4', fee: '0.04', xlanDelta: '0.002' }
    },
    {
      ...line,
      contract: id(4),
      size: '2.2',
      available: '2.2',
      quantity: '1.1',
      remaining: '1.1',
      marginBefore: '22',
      close: { ...fee, count: 1, quote: '110', margin: '11', fee: '0.11', xlanDelta: '0.0055' }
    }
  ],
  total: { ...fee, count: 2, quote: '150', margin: '15', fee: '0.15', xlanDelta: '0.0075' }
}
const q = { terms, stamp: 'b'.repeat(64), serverMs: ts + 25 }
const r = {
  seq: '8',
  owner,
  id: terms.id,
  symbol: 'SOL',
  direction: 'long',
  quantity: '1.5',
  createdMs: ts + 2500,
  terms,
  orders: [id(5), id(6)],
  before: '1',
  after: '9'
}
test('比例向下对齐交易步长，数量不使用浮点四舍五入', () => {
  assert.equal(estimate('0.0003', { percent: 50 }), '0.0001')
  assert.equal(estimate('999999999.9999', { percent: 99 }), '989999999.9999')
  assert.equal(estimate('1', { percent: 1 }), '0.01')
  assert.equal(estimate('1', { quantity: '.2200' }), '0.22')
  for (const input of [
    { quantity: '-0.1' },
    { quantity: '0.12345' },
    { quantity: '1e-4' },
    { percent: 101 },
    { percent: 0 },
    { percent: 50, quantity: '1' }
  ])
    assert.equal(estimate('1', input), '')
})
test('仓位按方向区分，审核可平量和账户', () => {
  const p = { owner, items: [group, { ...group, direction: 'short' }], serverMs: ts, maxOrders: 32 }
  assert.ok(validGroups(p, owner))
  assert.ok(!validGroups(p, id(9)))
  assert.ok(!validGroups({ ...p, items: [group, group] }, owner))
  assert.ok(!validGroups({ ...p, items: [{ ...group, locked: '0' }] }, owner))
  assert.ok(validGroups({ ...p, items: [{ ...group, pnl: null, mark: null }] }, owner))
})
test('试算固定方向、数量、保护区间、分配方式和有效期', () => {
  assert.ok(validPreview(q, owner, req, group))
  assert.ok(!validPreview({ ...q, serverMs: ts + 45000 }, owner, req, group))
  assert.ok(!validPreview(q, owner, req, { ...group, available: '3.1' }))
  assert.ok(!validPreview(q, owner, { ...req, allocation: 'newest' }, group))
  assert.deepEqual(reduceCommand(q), { kind: 'position_reduce', symbol: 'SOL', terms, stamp: q.stamp })
  for (const changes of [
    { low: '98' },
    { price: '101' },
    { positions: 1 },
    { net: '15' },
    { freeAfter: '1958' },
    { heldAfter: '0' },
    { available: '3.2' },
    { request: { ...req, direction: 'short' } }
  ]) {
    assert.ok(!validTerms({ ...terms, ...changes }, owner))
  }
})
test('逐笔核对保证金、成交、抵扣和平台币，重复子委托或已变更的回执不能当作成功', () => {
  assert.ok(validReduction(r, owner, terms))
  for (const change of [
    { margin: '0.1' },
    { count: 2 },
    { fee: '0.031' },
    { xlanDelta: '0.1' },
    { worst: '97' }
  ]) {
    const copy = structuredClone(terms)
    Object.assign(copy.lines[0].close, change)
    assert.ok(!validTerms(copy, owner))
  }
  const copy = structuredClone(terms)
  copy.lines[1].contract = id(3)
  assert.ok(!validTerms(copy, owner))
  assert.ok(!validReduction({ ...r, orders: [id(5), id(5)] }, owner))
  assert.ok(!validReduction(r, owner, { ...terms, id: id(10) }))
})
test('按减仓、仓位或子委托编号查本人记录，客服只带回执编号', () => {
  const p = { scope: 'mine', owner, next: null, items: [r] }
  for (const ref of [r.id, id(3), id(4), ...r.orders]) assert.ok(validPage(p, owner, ref, 'SOL'))
  assert.ok(!validPage(p, owner, id(11), 'SOL'))
  assert.ok(!validPage(p, owner, '', 'BTC'))
  assert.ok(!validPage(p, id(11), r.id, 'SOL'))
  const key = receiptFromRoute({ receiptType: 'position_reduce', reference: r.id })
  assert.deepEqual(key, { type: 'position_reduce', id: r.id })
  assert.equal(receiptQuantity({ key, amount: '1.5', asset: 'SOL' }), 'SOL/USDT · 1.5 SOL')
})
