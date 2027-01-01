import test from 'node:test'
import assert from 'node:assert/strict'
import {
  commandBody,
  validPending,
  validPreview,
  validPools,
  validHistory,
  validEvent,
  projected,
  percent,
  estimateLabel,
  maxAmount,
  normalize
} from '../utils/launchpool.js'
import { validXlanPage } from '../utils/xlan.js'
import { receiptFromRoute, receiptQuantity } from '../utils/support.js'

const owner = 'buyer',
  id = '7b707dd9-27d9-45c8-8658-d79c47d6e72e',
  pool = 'b31f9162-97b9-4c42-884f-4af2111e3261'
const startMs = 1700000000000,
  endMs = startMs + 60000,
  atMs = startMs + 20000
const mine = {
  member: id,
  joinedMs: startMs + 1000,
  last: id,
  position: '0.01',
  settled: false,
  weight: '19000000000',
  estimate: '3.33333333'
}
const x = {
  id: pool,
  seq: '2',
  asset: 'USDT',
  state: 'open',
  budget: '10',
  cap: '0.0125',
  paid: '0',
  returned: '0',
  locked: '0.03',
  startMs,
  endMs,
  atMs,
  done: 0,
  participants: 3,
  totalWeight: '57000000000',
  completedMs: null,
  mine
}
const profile = { owner, scope: 'mine', serverMs: atMs, next: null }
const page = { ...profile, available: '0.004', locked: '0.01', items: [x] }
const request = { action: 'redeem', amount: '0.001', pool }
const terms = {
  ...request,
  id: 'f8ed4b44-6e1a-4908-9a7d-b2815148d58c',
  owner,
  policy: pool,
  revision: id,
  asset: 'USDT',
  budget: x.budget,
  cap: x.cap,
  minutes: 1,
  locked: page.locked,
  available: page.available,
  position: mine.position,
  remaining: '0.009',
  quotedMs: atMs,
  expiresMs: endMs,
  endMs
}
const quote = { terms, serverMs: atMs, stamp: '9'.repeat(64), authenticatorRequired: false }
const event = {
  owner,
  id: terms.id,
  pool,
  action: terms.action,
  asset: x.asset,
  seq: '4',
  delta: '-0.001',
  position: '0.009',
  paid: '0',
  lockMove: '39',
  credit: null,
  debit: null,
  weight: mine.weight,
  atMs: atMs + 120
}

test('reward share keeps exact atomic precision through a full month and rounds each member down', () => {
  const w = '25919999999999999999999999'
  assert.equal(projected('10', w, w), '10')
  assert.equal(projected('10', '1', '3'), '3.33333333')
  assert.equal(projected('10', '0', '0'), '0')
  assert.equal(projected('10', '1', '0'), null)
  assert.equal(projected('0.00000001', '1', '2'), '0')
  assert.equal(percent('1', w), '<0.0001%')
  assert.equal(percent('1', '3'), '33.3333%')
  assert.equal(percent('0', '0'), '0%')
})
test('stake respects both the personal cap and free balance, redemption only the outstanding principal', () => {
  assert.equal(maxAmount(x, page.available, 'stake'), '0.0025')
  assert.equal(maxAmount(x, '0.00000001', 'stake'), '0.00000001')
  assert.equal(maxAmount(x, '0', 'redeem'), '0.01')
  assert.equal(normalize(' .0025000 ', '0.0025'), '0.0025')
  for (const v of [0, -2, '0.000000001', '1e-8', 'abc', '0.00250001'])
    assert.equal(normalize(v, '0.0025'), '')
})
test('personal snapshot rejects another account, leaked funding details, mismatched weights and pages', () => {
  assert.equal(validPools(page, owner, x.asset, pool), true)
  for (const p of [
    { owner: 'support' },
    { items: [], balances: {} },
    { next: '3' },
    { locked: '0.009' },
    { items: [x, x] }
  ])
    assert.equal(validPools({ ...page, ...p }, owner), false)
  for (const r of [
    { sponsor: 'admin' },
    { cap: '0.005' },
    { state: 'completed' },
    { totalWeight: '1' },
    { participants: 0 },
    { done: 1 },
    { mine: { ...mine, estimate: '3.33333334' } }
  ])
    assert.equal(validPools({ ...page, items: [{ ...x, ...r }] }, owner), false)
  assert.equal(validPools(page, owner, 'ETH'), false)
})
test('completed rounds account for remainder and distinguish no reward from a spot credit', () => {
  const closed = {
    ...x,
    state: 'completed',
    locked: '0',
    atMs: endMs,
    completedMs: endMs + 500,
    paid: '9.99999999',
    returned: '0.00000001',
    done: 3,
    mine: { ...mine, position: '0', settled: true }
  }
  const check = (r) => validPools({ ...page, serverMs: endMs + 500, items: [r], locked: '0' }, owner)
  assert.equal(check(closed), true)
  assert.equal(check({ ...closed, returned: '0' }), false)
  assert.equal(estimateLabel(closed), '现货已到账')
  assert.equal(estimateLabel({ ...closed, mine: { ...closed.mine, estimate: '0' } }), '本期无奖励')
  assert.equal(estimateLabel({ ...closed, mine: { member: null } }), '本期未参与')
})
test('preview matches the request, stake revision, current free and held values and server deadline', () => {
  const check = (q) => validPreview(q, owner, request, x, page)
  assert.equal(check(quote), true)
  for (const patch of [{ authenticatorRequired: true }, { serverMs: endMs }, { stamp: 'bad' }])
    assert.equal(check({ ...quote, ...patch }), false)
  for (const patch of [
    { minutes: 2 },
    { owner: 'other' },
    { available: '0' },
    { locked: '0' },
    { cap: '0.011' },
    { asset: 'ETH' },
    { position: '0.02' },
    { remaining: '0.002' },
    { policy: '' },
    { revision: '' },
    { expiresMs: endMs + 1 }
  ])
    assert.equal(check({ ...quote, terms: { ...terms, ...patch } }), false)
})
test('a saved request can be resolved after reload without order-only fields, approval codes or new nonces', () => {
  const body = commandBody(quote)
  const saved = JSON.parse(
    JSON.stringify({ owner, body, key: 'xlan-pool-case', nonce: 'launch-client-123456' })
  )
  assert.equal(validPending(saved, owner), true)
  assert.equal(validPending(saved, 'other'), false)
  assert.equal(validPending({ ...saved, body: { ...body, kind: 'launch_stake' } }, owner), false)
  assert.equal(validPending({ ...saved, body: { ...body, verification: {} } }, owner), false)
  assert.equal(validPending({ ...saved, body: { ...body, stamp: '' } }, owner), false)
  assert.equal(validPending({ ...saved, body: null }, owner), false)
  assert.equal(validPending({ ...saved, nonce: 'x' }, owner), false)
  assert.equal(validEvent(event, owner, terms), true)
  for (const patch of [
    { owner: 'staff' },
    { delta: '0.001' },
    { lockMove: null },
    { paid: '1' },
    { position: '0' },
    { atMs: endMs },
    { debit: '2' }
  ])
    assert.equal(validEvent({ ...event, ...patch }, owner, terms), false)
})
test('maturity receipt records unlocking and reward separately with a private support reference', () => {
  const paid = {
    ...event,
    seq: '6',
    action: 'settle',
    delta: '-0.009',
    position: '0',
    atMs: endMs + 81,
    paid: '3.33333333',
    credit: '45'
  }
  const feed = { ...profile, items: [paid], serverMs: paid.atMs }
  assert.equal(validHistory(feed, owner, paid.id, pool), true)
  assert.equal(validHistory(feed, owner, id), false)
  assert.equal(validHistory(feed, owner, '', paid.id), false)
  assert.equal(validEvent({ ...paid, credit: null }, owner), false)
  assert.equal(validEvent({ ...paid, delta: '0', lockMove: null }, owner), true)
  assert.equal(validEvent({ ...paid, paid: '0', credit: null }, owner), true)
  const key = receiptFromRoute({ receiptType: 'launchpool', reference: paid.id })
  assert.deepEqual(key, { type: 'launchpool', id: paid.id })
  assert.equal(
    receiptQuantity({ key, state: 'settle', asset: paid.asset, amount: paid.paid }),
    '奖励到账 3.33333333 USDT'
  )
  assert.equal(receiptQuantity({ key, state: 'settle', asset: paid.asset, amount: '0' }), '本期无奖励')
})
test('platform balance reconciles free plus held and retains backward compatibility for older responses', () => {
  const s = {
    ...profile,
    items: [],
    mode: 'auto',
    revision: '0',
    earnPercent: 5,
    refundPercent: 20,
    earned: '0.023',
    spent: '0.009',
    available: '0.004',
    locked: '0.01',
    total: '0.014',
    supply: { issued: '1', burned: '0.5', circulating: '0.5', cap: '100000000' }
  }
  assert.equal(validXlanPage(s, owner), true)
  assert.equal(validXlanPage({ ...s, total: '0.004' }, owner), false)
  const { locked, total, ...older } = s
  assert.equal(validXlanPage({ ...older, available: total }, owner), true)
})
