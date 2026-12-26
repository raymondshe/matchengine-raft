import assert from 'node:assert/strict'
import test from 'node:test'
import sha256 from 'js-sha256'
import {
  reversalBand,
  validTerms,
  validPreview,
  validReversal,
  validReversalPage,
  reversalCommand
} from '../utils/reversals.js'
import { receiptFromRoute, receiptQuantity } from '../utils/support.js'

const key = (n) => '00000000-0000-4000-8000-' + String(n).padStart(12, '0')
const owner = key(1),
  contract = key(2)
const time = 1797078600000
const request = { contract, bandBps: 100, leverage: 5 }
const lot = {
  owner,
  contract,
  symbol: 'SOL',
  side: 'long',
  entry: '100',
  quantity: '1',
  margin: '10',
  leverage: 10,
  mark: { price: '100', fresh: true },
  free: '190',
  ownTrigger: '90.4522613'
}
const fee = { count: 2, waived: '0', bnbFee: '0', vipUsdt: '0', vipBnb: '0', xlanRefund: '0' }
const terms = {
  owner,
  request,
  id: key(3),
  revision: 'a'.repeat(64),
  feeRevision: '1',
  takerPpm: 1000,
  symbol: 'SOL',
  side: 'long',
  direction: 'short',
  quantity: '1',
  priorLeverage: 10,
  priorTrigger: lot.ownTrigger,
  nearestTrigger: '118.20895523',
  entry: '100',
  mark: '100',
  low: '99',
  high: '101',
  price: '99',
  observedMs: time - 500,
  quotedMs: time,
  expiresMs: time + 45000,
  guard: 'off',
  stops: 1,
  entryProtections: 0,
  freeBefore: '190',
  heldBefore: '10',
  freeAfter: '180.3604',
  heldAfter: '19.84',
  close: {
    ...fee,
    quote: '100.4',
    average: '100.4',
    best: '101',
    worst: '100',
    fee: '0.1004',
    pnl: '0.4',
    margin: '10',
    xlanDelta: '0.00502',
    levels: 'b'.repeat(64)
  },
  open: {
    ...fee,
    quote: '99.2',
    average: '99.2',
    best: '100',
    worst: '99',
    fee: '0.0992',
    pnl: '0',
    margin: '19.84',
    xlanDelta: '0.00496',
    levels: sha256('[[10000000000,20000000],[9900000000,80000000]]')
  }
}
const q = { terms, stamp: 'b'.repeat(64), serverMs: time + 20 }
const receipt = {
  seq: '40',
  id: terms.id,
  owner,
  contract,
  terms,
  createdMs: time + 1000,
  symbol: 'SOL',
  direction: 'short',
  quantity: '1',
  closeOrder: key(4),
  openOrder: key(5),
  closeFirst: '2',
  closeLast: '3',
  openFirst: '4',
  openLast: '5',
  before: '8',
  between: '11',
  after: '14',
  lots: [
    { id: key(6), quantity: '0.2', entry: '100', margin: '4', fill: '4', ownTrigger: '119.40298508' },
    { id: key(7), quantity: '0.8', entry: '99', margin: '15.84', fill: '5', ownTrigger: terms.nearestTrigger }
  ]
}

test('反手保护价按 0.01 USDT 档位向内收窄', () => {
  assert.deepEqual(reversalBand('100.12345678', 100), ['99.13', '101.12'])
  assert.deepEqual(reversalBand('100', 50), ['99.5', '100.5'])
  for (const [n, b] of [
    ['0', 50],
    ['0.001', 100],
    ['100', 80],
    ['1e2', 100]
  ])
    assert.equal(reversalBand(n, b), null)
})
test('试算必须匹配本人仓位、杠杆、数量和时限', () => {
  assert.equal(validPreview(q, owner, request, lot), true)
  assert.deepEqual(reversalCommand(q), { kind: 'position_reverse', contract, terms, stamp: q.stamp })
  for (const x of [
    { owner: key(8) },
    { quantity: '2' },
    { side: 'short' },
    { blocked: '已冻结' },
    { margin: '11' },
    { ownTrigger: '91' }
  ])
    assert.equal(validPreview(q, owner, request, { ...lot, ...x }), false)
  assert.equal(validPreview(q, owner, { ...request, leverage: 10 }, lot), false)
  assert.equal(validPreview({ ...q, serverMs: terms.expiresMs }, owner, request, lot), false)
})
test('反手试算复核资金变化、保护价和净返费上限', () => {
  for (const x of [
    { direction: 'long' },
    { low: '98' },
    { price: '101' },
    { heldBefore: '11' },
    { freeAfter: '180.36040001' },
    { takerPpm: -1 },
    { observedMs: time - 90001 },
    { open: { ...terms.open, vipUsdt: '0.1' } },
    { close: { ...terms.close, vipBnb: '0.1' } }
  ])
    assert.equal(validTerms({ ...terms, ...x }, owner), false)
})
test('开仓明细必须复算成交额、数量、首个强平触发价和逐笔顺序', () => {
  assert.ok(validReversal(receipt, owner, terms))
  assert.ok(!validReversal(receipt, owner, { ...terms, guard: 'auto' }))
  for (const x of [
    { fill: '5' },
    { entry: '100.01' },
    { ownTrigger: '117' },
    { margin: '4.1' },
    { id: key(7) },
    { quantity: '0.3' }
  ]) {
    assert.ok(!validReversal({ ...receipt, lots: [{ ...receipt.lots[0], ...x }, receipt.lots[1]] }, owner))
  }
  assert.ok(
    !validReversal(
      { ...receipt, terms: { ...terms, open: { ...terms.open, levels: '0'.repeat(64) } } },
      owner
    )
  )
})
test('反手记录按本人原仓、新仓、两张委托和反手号关联', () => {
  const p = { scope: 'mine', owner, next: null, items: [receipt] }
  for (const x of [contract, terms.id, key(4), key(5), key(6), key(7)])
    assert.ok(validReversalPage(p, owner, x))
  assert.ok(!validReversalPage(p, owner, key(9)))
  assert.ok(!validReversalPage(p, owner, '', 'ETH'))
  assert.ok(!validReversalPage({ ...p, scope: 'platform' }, owner))
  const ref = receiptFromRoute({ receiptType: 'position_reverse', reference: receipt.id })
  assert.equal(ref.type, 'position_reverse')
  assert.equal(receiptQuantity({ key: ref, amount: '1', asset: 'SOL' }), 'SOL/USDT · 1 SOL')
})
