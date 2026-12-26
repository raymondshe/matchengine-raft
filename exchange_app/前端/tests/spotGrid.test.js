import test from 'node:test'
import assert from 'node:assert/strict'
import {
  calculate,
  validQuote,
  validList,
  validDetail,
  quoteBody,
  validPending,
  validReply
} from '../utils/spotGrid.js'
const owner = 'ce302251-1dc6-49b9-abf4-08a333b26ec0',
  id = '4ba1980d-54cf-401e-8386-31b35775b01a'
const spec = {
  spacing: 'arithmetic',
  symbol: 'ETH',
  lower: '1800',
  upper: '2200',
  grids: 4,
  rounds: 2,
  quantity: '0.01',
  take: null,
  stop: null,
  seconds: 3600
}
const fees = { makerPpm: 500, takerPpm: 1000, revision: '1' }
const calc = (s = {}, m = '2000', f = fees) => calculate({ ...spec, ...s }, m, f)
const terms = {
  owner,
  id,
  spec,
  fees,
  mark: '2000',
  layout: calc(),
  previewMs: 100000,
  expiresMs: 160000,
  observedMs: 99000
}
const q = { terms, serverMs: 100000, stamp: '1'.repeat(64) }
test('网格复算两端资产、最高费率和卖出后可买回数量', () => {
  const x = calc()
  assert.deepEqual([x.quote, x.base, x.buyQty, x.pivot], ['37.37', '0.02', '0.0101', 2])
  assert.deepEqual(x.cells[1], { cell: 2, first: 'buy', bid: '1900', ask: '2000', spread: '0.79' })
  assert.equal(calc({}, '2300').base, '0')
  assert.equal(calc({}, '1700').quote, '0')
  assert.equal(calc({}, '2050').pivot, 2)
  assert.equal(
    calc({ symbol: 'BTC', quantity: '0.01' }, '2000', { ...fees, makerPpm: 0, takerPpm: 0 }).buyQty,
    '0.01'
  )
})
test('等比网格在整次幂位置和非整数档位都只向下取整一次', () => {
  const points = (m) => calc(m).cells.map((c) => c.ask)
  assert.deepEqual(points({ spacing: 'geometric', lower: '1000', upper: '16000' }), [
    '2000',
    '4000',
    '8000',
    '16000'
  ])
  assert.deepEqual(points({ spacing: 'geometric', lower: '1000', upper: '2000', grids: 2 }), [
    '1414.21',
    '2000'
  ])
  assert.equal(
    calc({ spacing: 'geometric', lower: '1000', upper: '1000000', grids: 32, quantity: '0.1' }).cells.length,
    32
  )
})
test('拒绝低于交易限额、倒置区间、错误保护价和无法补单的网格', () => {
  for (const fields of [
    { stop: '1800' },
    { take: '2100' },
    { upper: '1200' },
    { spacing: 'bad' },
    { quantity: '0.01001' },
    { grids: 33 },
    { quantity: '0.002' },
    { upper: '1801' },
    { rounds: 0 },
    { seconds: 2 }
  ])
    assert.throws(() => calc(fields))
})
test('核对预览账户、过期、手续费、方向、价格、尾差和请求恢复', () => {
  assert.ok(validQuote(q, owner, spec))
  for (const k of ['ask', 'bid', 'first', 'spread']) {
    const bad = structuredClone(q)
    bad.terms.layout.cells[0][k] = '0'
    assert.equal(validQuote(bad, owner, spec), false)
  }
  for (const k of ['base', 'quote', 'sellQty', 'buyQty']) {
    const bad = structuredClone(q)
    bad.terms.layout[k] = '0.00000001'
    assert.equal(validQuote(bad, owner, spec), false)
  }
  assert.equal(validQuote(q, id, spec), false)
  assert.equal(validQuote(q, owner, { ...spec, rounds: 1 }), false)
  assert.equal(validQuote({ ...q, serverMs: 160000 }, owner, spec), false)
  const p = { owner, key: 'action', nonce: '000000000000', body: quoteBody(q) }
  assert.ok(validPending(p, owner))
  const r = { owner, id, symbol: 'ETH', action: 'create', count: 4, kind: 'spot_grid', atMs: 100002 }
  assert.ok(validReply(r, p))
  assert.equal(validReply({ ...r, count: 3 }, p), false)
  assert.equal(validReply({ ...r, id: owner }, p), false)
})
test('核实每格最新方向与在途资金，不能混入其他账户或无关价格', () => {
  const heads = terms.layout.cells.map((c) => ({
    cell: c.cell,
    leg: 1,
    order: id,
    side: c.first,
    state: 'open',
    price: c.first === 'buy' ? c.bid : c.ask,
    remaining: c.first === 'buy' ? '0.0101' : '0.01',
    quantity: c.first === 'buy' ? '0.0101' : '0.01',
    prevented: '0'
  }))
  const totals = { base: '0', quote: '0', bnbFee: '0' }
  const plan = {
    owner,
    id,
    spec,
    terms,
    seq: '1',
    createdMs: 100100,
    expiresMs: 3700100,
    endedMs: null,
    state: 'active',
    reason: '',
    open: 4,
    orders: 4,
    completed: 0,
    cancelled: 0,
    heldQuote: '37.37',
    heldBase: '0.02',
    heads,
    totals: { net: totals, paired: totals }
  }
  const item = { ...heads[0], atMs: 100100, seq: '4', filled: '0', cash: '0', fee: '0', bnbFee: '0' }
  const d = { owner, scope: 'mine', items: [item], next: null, plan, serverMs: 100102 }
  assert.ok(validDetail(d, owner, id))
  assert.ok(validList({ ...d, items: [plan] }, owner, true))
  assert.equal(validDetail(d, id, id), false)
  assert.equal(validDetail({ ...d, items: [{ ...item, side: 'sell' }] }, owner, id), false)
  plan.heldQuote = '37.37000001'
  assert.equal(validDetail(d, owner, id), false)
})
