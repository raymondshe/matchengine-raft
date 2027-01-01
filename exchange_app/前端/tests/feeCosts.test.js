import test from 'node:test'
import assert from 'node:assert/strict'
import Decimal from 'decimal.js'
import { feeCostModel, feeQuery, initialFees, feeOrderLabel } from '../../shared/security/fee-costs.js'

const order = '21dd08d3-e7c8-453a-ab1b-1940583992b1'
const f = { ...initialFees('owner'), days: 1, end: '2026-01-01' }
const period = { days: 1, start: f.end, end: f.end }
const line = {
  order,
  fill: '9700000000000123456',
  revision: '11',
  atMs: Date.parse('2025-12-31T16:00:00Z'),
  side: 'buy',
  role: 'taker',
  market: 'perp',
  symbol: 'SOL',
  intent: 'open',
  quantity: '2',
  price: '100',
  ratePpm: 1000,
  carryIn: 0,
  standardAsset: 'USDT',
  standardFee: '0.2',
  asset: 'USDT',
  paid: '0.2',
  waived: '0',
  pending: false,
  bnbState: null,
  xlanId: order,
  vipId: order,
  inviteId: order,
  xlanDelta: '-0.04',
  xlanRefund: '0.04',
  vipRefund: '0.008',
  friendRefund: '0.0076',
  net: '0.1444'
}
const bucket = {
  asset: 'USDT',
  count: 1,
  paid: '0.2',
  waived: '0',
  xlanRefund: '0.04',
  vipRefund: '0.008',
  friendRefund: '0.0076',
  net: '0.1444',
  pending: 0,
  provisional: '0',
  makerNet: '0',
  takerNet: '0.1444'
}
const report = (r = {}, c = {}, s = {}) => ({
  filters: { owner: f.owner, order: null, symbol: 'all', market: 'all', asset: 'all', period },
  items: [{ ...line, ...r }],
  summary: { earned: '0', spent: '0.04', currencies: [{ ...bucket, ...c }], ...s },
  next: null
})
const empty = {
  xlanDelta: '0',
  xlanRefund: '0',
  vipRefund: '0',
  friendRefund: '0',
  xlanId: null,
  vipId: null,
  inviteId: null
}
const unpaid = { paid: '0', xlanRefund: '0', vipRefund: '0', friendRefund: '0', net: '0', takerNet: '0' }

test('personal requests omit UID and admin order searches never inherit the current calendar', () => {
  const query = (...args) => new URL(feeQuery(...args), 'https://example.invalid').searchParams
  const m = query(f)
  assert.equal(m.has('uid'), false)
  assert.equal(m.has('scope'), false)
  assert.equal(m.get('end'), f.end)
  const a = query({ ...f, owner: 'x&market=test', order }, 'token', true)
  assert.equal(a.get('scope'), 'platform')
  assert.equal(a.get('uid'), 'x&market=test')
  assert.equal(a.get('order'), order)
  assert.equal(a.has('days') || a.has('end'), false)
  assert.equal(a.get('before'), 'token')
  assert.equal(feeOrderLabel({ ...line, intent: 'close' }), '永续 · 平空 · 吃单')
})
for (const [name, model] of [
  ['desk', feeCostModel()],
  ['mobile', feeCostModel(Decimal.clone({ precision: 80, toExpPos: 90 }))]
]) {
  const check = (r) => model.valid(r, f)
  test(name + ' counts only personal rebates and rejects even a one-unit mismatch', () => {
    assert.ok(check(report()))
    assert.equal(model.refund(line), '0.0556')
    assert.deepEqual(model.proof(report().summary), [
      ['返还明细', 'XLAN 抵扣返还 0.04 USDT · VIP返还 0.008 USDT · 好友返还 0.0076 USDT'],
      ['已结算净支出', '0.1444 USDT'],
      ['抵扣销毁', '0.04 XLAN']
    ])
    for (const bad of [
      { vipId: null },
      { net: '0.14440001' },
      { xlanDelta: '0.04' },
      { inviteId: null },
      { paid: '0.20' },
      { carryIn: -1 },
      { price: '99' },
      { ratePpm: 1001 },
      { quantity: 2 },
      { atMs: line.atMs - 1 },
      { atMs: line.atMs + 86400000 }
    ])
      assert.equal(check(report(bad)), false, JSON.stringify(bad))
    assert.equal(check(report({}, { makerNet: '0.1444', takerNet: '0' })), false)
    assert.equal(check(report({}, {}, { spent: '0' })), false)
    assert.equal(check(report({}, {}, { currencies: [bucket, bucket] })), false)
    assert.equal(model.valid(report(), { ...f, owner: 'someone' }), false)
    assert.equal(model.valid(report(), { ...f, order }), false)
    const r = report()
    r.filters = { ...r.filters, order, period: null }
    assert.ok(model.valid(r, initialFees('owner', order)))
    r.items[0].order = '11dd08d3-e7c8-453a-ab1b-1940583992b1'
    assert.equal(model.valid(r, initialFees('owner', order)), false)
  })
  test(name + ' pending margin BNB is excluded from settled cost and support evidence', () => {
    const r = report(
      {
        ...empty,
        market: 'margin',
        standardAsset: 'SOL',
        standardFee: '0.002',
        asset: 'SOL',
        paid: '0.002',
        net: null,
        bnbState: 'pending',
        pending: true
      },
      { ...unpaid, asset: 'SOL', pending: 1, provisional: '0.002' },
      { spent: '0' }
    )
    assert.ok(check(r))
    assert.deepEqual(model.proof(r.summary), [['待结算暂扣', '0.002 SOL（1 笔）']])
    r.items[0].net = '0'
    assert.equal(check(r), false)
    const b = report(
      { ...empty, asset: 'BNB', paid: '0.000375', net: '0.000375', bnbState: 'applied' },
      { ...unpaid, asset: 'BNB', paid: '0.000375', takerNet: '0.000375', net: '0.000375' },
      { spent: '0' }
    )
    assert.ok(check(b))
    b.items[0].asset = 'USDT'
    assert.equal(check(b), false)
  })
  test(name + ' handles one atom carry and very large amounts without scientific notation', () => {
    const r = report(
      {
        ...empty,
        quantity: '0.00000001',
        price: '1',
        carryIn: 999000,
        standardFee: '0.00000001',
        paid: '0.00000001',
        net: '0.00000001'
      },
      { ...unpaid, paid: '0.00000001', takerNet: '0.00000001', net: '0.00000001' },
      { spent: '0' }
    )
    assert.ok(check(r))
    r.items[0].carryIn--
    assert.equal(check(r), false)
    assert.equal(
      model.refund({ ...line, vipRefund: '1000000000000000.00000001' }),
      '1000000000000000.04760001'
    )
  })
  test(name + ' rejects cursor drift, repeated or reordered fills and cross-page summaries', () => {
    const r = report({}, { count: 21 })
    const at = line.atMs / 1000
    r.items = Array.from({ length: 20 }, (_, i) => ({ ...line, fill: String(21 - i) }))
    const cursor = (id, fill) => id + '.' + at + '.' + fill + '.buy.' + 'a'.repeat(64)
    r.next = cursor(21, 2)
    assert.equal(check(r), false)
    const c = r.summary.currencies[0]
    Object.assign(c, {
      paid: '4.2',
      xlanRefund: '0.84',
      vipRefund: '0.168',
      friendRefund: '0.1596',
      net: '3.0324',
      takerNet: '3.0324'
    })
    r.summary.spent = '0.84'
    assert.ok(check(r))
    r.next = cursor(21, 1)
    assert.equal(check(r), false)
    r.next = cursor(21, 2)
    r.items[5].fill = r.items[4].fill
    assert.equal(check(r), false)
    const last = report({ fill: '1' })
    assert.equal(model.valid(last, f, r.next, r.summary), false)
    last.summary = null
    assert.ok(model.valid(last, f, r.next, r.summary))
    last.items[0].fill = '2'
    assert.equal(model.valid(last, f, r.next, r.summary), false)
  })
}
