import test from 'node:test'
import assert from 'node:assert/strict'
import {
  priceBand,
  closeCapacity,
  calculate,
  validQuote,
  validReply,
  validDetail,
  validList,
  validPending,
  quoteBody
} from '../utils/scaled.js'

const owner = 'd4a2094d-81a4-43c3-a0e2-b3fa1d2de002'
const id = '545acee0-1744-4bb9-ad67-6a991f7a3f09'
const spec = {
  market: 'spot',
  side: 'buy',
  quantity: '0.03',
  lower: '1800',
  upper: '2000',
  parts: 3,
  distribution: 'flat',
  variance: 0,
  postOnly: false,
  leverage: 1,
  contract: null,
  effect: 'NO_SIDE_EFFECT',
  symbol: 'ETH'
}
const fees = { makerPpm: 500, takerPpm: 1000, revision: '1' }
const ladder = (values = {}, key = 'test') => calculate({ ...spec, ...values }, key, fees)
const snapshot = {
  layout: ladder(),
  fees,
  available: '300',
  credit: '0',
  borrow: '0',
  mark: null,
  observedMs: null,
  best: '1890',
  crosses: true,
  capacity: { available: 200, rule: { scope: 'spot', symbol: 'ETH', revision: '0' } }
}
const at = 1796000000000
const quote = {
  terms: { owner, id, spec, snapshot, previewMs: at, expiresMs: at + 60000 },
  serverMs: at,
  stamp: 'd'.repeat(64)
}

test('价格上下界向内取整，档位保留两端且中间半厘向上取整', () => {
  assert.deepEqual(priceBand('123.456', 5), { lower: '117.29', upper: '129.62' })
  assert.equal(priceBand('0', 5), null)
  const r = ladder({ lower: '1899.99', upper: '1900.02' })
  assert.deepEqual(
    r.rows.map((x) => x.price),
    ['1899.99', '1900.01', '1900.02']
  )
  assert.equal(ladder().total, '57')
  assert.equal(ladder().average, '1900')
})

test('三档分配保留最后一手，随机结果按批次复算', () => {
  const check = (distribution) =>
    ladder({ quantity: '0.0301', distribution, variance: distribution === 'random' ? 10 : 0 })
  for (const [shape, want] of Object.entries({
    flat: ['0.01', '0.01', '0.0101'],
    ascending: ['0.005', '0.01', '0.0151'],
    descending: ['0.0151', '0.01', '0.005'],
    random: ['0.0095', '0.01', '0.0106']
  }))
    assert.deepEqual(
      check(shape).rows.map((r) => r.quantity),
      want
    )
  assert.equal(check('random').average, '1903.65448505')
  assert.equal(check('random').required, '57.3')
  assert.equal(ladder({ quantity: '0.2', parts: 20 }).rows.length, 20)
})

test('不足一手、精度不符、逐档最低额或委托总额超限均拒绝', () => {
  for (const bad of [
    { parts: 21 },
    { parts: 1 },
    { quantity: '0.03101' },
    { quantity: '0.0003' },
    { lower: '1800.001' },
    { lower: '1999.99' },
    { effect: 'MARGIN_BUY' },
    { postOnly: 1 },
    { symbol: 'DOGE' },
    { leverage: 3 },
    { variance: 5 },
    { distribution: 'random', variance: 11 },
    { distribution: 'random', variance: 1, quantity: '0.01' },
    { quantity: '1000000000' },
    { quantity: '3e-2' },
    { contract: id }
  ]) {
    assert.throws(() => ladder(bad))
  }
})

test('合约逐手计提挂单费用，指定仓位平仓只冻结可平数量', () => {
  const open = { market: 'futures', symbol: 'SOL', quantity: '3', lower: '98', upper: '102', leverage: 5 }
  assert.equal(ladder(open).required, '60.3')
  const closed = ladder({ ...open, side: 'sell', contract: id, leverage: 1, quantity: '0.0003' })
  assert.equal(closed.intent, 'close')
  assert.equal(closed.required, '0.0003')
  assert.equal(closed.asset, 'SOL')
  assert.throws(() => ladder({ ...open, contract: id }))
})

test('预览绑定账户、签章格式、有效期、盘口、可用名额和逐档结果', () => {
  assert.ok(validQuote(quote, owner, spec))
  assert.ok(!validQuote(quote, id, spec))
  for (const mutate of [
    (q) => (q.stamp = 'x'),
    (q) => q.terms.expiresMs++,
    (q) => (q.terms.snapshot.capacity.available = 2),
    (q) => (q.terms.snapshot.layout.rows[0].price = '1700'),
    (q) => (q.terms.snapshot.crosses = false),
    (q) => (q.terms.snapshot.layout.average = '1890'),
    (q) => (q.terms.spec.side = 'sell')
  ]) {
    const q = structuredClone(quote)
    mutate(q)
    assert.equal(validQuote(q, owner, spec), false)
  }
})

test('逐仓卖出核对真实缺口、借款上限与标记价格范围', () => {
  const s = { ...spec, market: 'margin', side: 'sell', effect: 'AUTO_BORROW_REPAY' }
  const layout = calculate(s, id, fees)
  assert.equal(layout.wallet, 'margin:ETH')
  const q = structuredClone(quote)
  q.terms.spec = s
  Object.assign(q.terms.snapshot, {
    layout,
    mark: '2000',
    observedMs: at,
    available: '0.01',
    credit: '0.02',
    borrow: '0.02'
  })
  q.terms.snapshot.capacity.rule.scope = 'margin'
  assert.ok(validQuote(q, owner, s))
  for (const bad of [
    { credit: '0.019' },
    { borrow: '0.021' },
    { mark: '2000.01' },
    { mark: null },
    { observedMs: 0 }
  ])
    assert.ok(
      !validQuote({ ...q, terms: { ...q.terms, snapshot: { ...q.terms.snapshot, ...bad } } }, owner, s)
    )
})

test('同一请求的恢复回执需要匹配批次、方向来源和账户', () => {
  const p = { key: 'stored', nonce: 'operation-id-12345', owner, body: quoteBody(quote) }
  const r = {
    owner,
    id,
    kind: 'scaled_order',
    symbol: 'ETH',
    market: 'spot',
    quantity: '0.03',
    count: 3,
    atMs: at
  }
  assert.ok(validPending(p, owner) && validReply(r, p))
  assert.ok(!validPending(p, id) && !validPending({ ...p, nonce: 'short' }, owner))
  for (const bad of [
    { id: owner },
    { owner: id },
    { atMs: 0 },
    { market: 'margin' },
    { count: 2 },
    { quantity: '0.02' }
  ])
    assert.ok(!validReply({ ...r, ...bad }, p))
  const c = { ...p, body: { kind: 'scaled_cancel', id } }
  assert.ok(validReply({ ...r, count: 1, quantity: '0.01', kind: 'scaled_cancel' }, c))
  assert.ok(!validReply(r, c))
})
test('部分成交回报以实际成交额计算均价，区分挂单、成交、撤单', () => {
  const summary = {
    owner,
    id,
    spec,
    seq: '1',
    state: 'active',
    open: 2,
    createdMs: at,
    wallet: 'spot',
    limitAverage: '1900',
    filled: '0.012',
    resting: '0.018'
  }
  const list = { scope: 'mine', owner, items: [summary] }
  assert.ok(validList(list, owner, true))
  assert.equal(validList(list, owner, false), false)
  const batch = {
    ...summary,
    snapshot,
    cancel: null,
    execution: { cash: '22.68', held: '34', borrowed: '0', average: '1890' }
  }
  const items = snapshot.layout.rows.map((r, i) => ({
    ...r,
    id: id.slice(0, -1) + i,
    state: i === 1 ? 'filled' : 'open',
    fills: i ? 1 : 0,
    average: i ? '1890' : null,
    borrowed: '0',
    prevented: '0',
    held: ['18', '0', '16'][i],
    remaining: ['0.01', '0', '0.008'][i],
    filled: ['0', '0.01', '0.002'][i],
    cash: ['0', '18.9', '3.78'][i],
    commission: { asset: 'ETH', paid: ['0', '0.00001', '0.000002'][i], waived: '0' }
  }))
  const d = { scope: 'mine', owner, batch, items, next: null }
  assert.ok(validDetail(d, owner, id))
  for (const mutate of [
    (x) => (x.batch.execution.average = '1900'),
    (x) => (x.items[0].id = x.items[1].id),
    (x) => (x.items[1].average = '1900'),
    (x) => (x.items[2].remaining = '0'),
    (x) => (x.batch.execution.held = '18'),
    (x) => (x.items[1].commission.paidByAsset = [null]),
    (x) => (x.batch.state = 'filled'),
    (x) => (x.batch.limitAverage = '1890'),
    (x) => (x.items[2].fills = 0),
    (x) => (x.items[2].borrowed = '0.001')
  ]) {
    const broken = structuredClone(d)
    mutate(broken)
    assert.equal(validDetail(broken, owner, id), false)
  }
  for (const r of items)
    if (r.state === 'open') {
      r.state = 'cancelled'
      r.held = '0'
    }
  Object.assign(batch, {
    open: 0,
    state: 'partial',
    resting: '0',
    cancel: { count: 2, quantity: '0.018', atMs: at }
  })
  batch.execution.held = '0'
  assert.ok(validDetail(d, owner, id))
  batch.cancel.quantity = '0.02'
  assert.ok(!validDetail(d, owner, id))
})
test('平仓数量与已占用量相加必须精确等于当前持仓', () => {
  const lot = { quantity: '0.3', pendingClose: '0.2', closeable: '0.1' }
  assert.ok(closeCapacity(lot))
  for (const p of [
    { closeable: '0.3' },
    { pendingClose: '0.20000001' },
    { pendingClose: '-0.2' },
    { closeable: undefined }
  ]) {
    assert.equal(closeCapacity({ ...lot, ...p }), false)
  }
})
