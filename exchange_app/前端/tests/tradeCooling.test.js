import test from 'node:test'
import assert from 'node:assert/strict'
import sha256 from 'js-sha256'
import {
  beijing,
  remaining,
  periods,
  validTerms,
  validLine,
  matches,
  validPreview,
  coolingBody,
  validPending,
  validReceipt,
  validPage
} from '../utils/tradeCooling.js'
import { receiptNames, receiptQuantity, receiptFromRoute } from '../utils/support.js'

const owner = 'customer',
  t = Date.UTC(2026, 11, 31, 16),
  day = 86400000
const uuid = (n) => '11111111-2222-3333-4444-' + String(n).padStart(12, '0')
const order = {
  held: '20',
  id: uuid(1),
  kind: 'order',
  price: '100',
  quantity: '1',
  side: 'buy',
  state: 'open',
  symbol: 'SOL'
}
const condition = {
  held: '0',
  id: uuid(2),
  kind: 'conditional',
  price: '102',
  quantity: '1',
  side: 'sell',
  state: 'queued',
  symbol: 'SOL'
}
const preview = (market = 'futures', days = 7) => {
  const items = market === 'futures' ? [{ ...order }, { ...condition }] : []
  const impact = {
    orders: items.length / 2,
    conditions: items.length / 2,
    release: items.length ? '20' : '0',
    fingerprint: sha256(JSON.stringify(items))
  }
  return {
    terms: { owner, market, days, previewMs: t, expiresMs: t + 60000, impact },
    stamp: 'a'.repeat(64),
    items,
    serverMs: t
  }
}
function receipt(q = preview()) {
  const { owner, market, days, impact } = q.terms
  return {
    kind: 'trade_cooling',
    seq: '9007199254740993',
    id: uuid(3),
    owner,
    market,
    days,
    startedMs: t + 1,
    untilMs: t + 1 + days * day,
    impact,
    movement: impact.release === '0' ? null : '9007199254740994'
  }
}
test('展示北京时间并向上取整剩余秒数，不把本机跨日当作到期', () => {
  assert.equal(beijing(t), '2027-01-01 00:00:00')
  assert.equal(beijing(0), '—')
  assert.equal(remaining(day + 1), '1 天 00:00:01')
  assert.equal(remaining(day - 1000), '23:59:59')
  assert.equal(remaining(-1), '00:00:00')
  assert.deepEqual(periods, [1, 3, 7, 30])
  for (const days of periods)
    for (const market of ['futures', 'margin']) {
      const q = preview(market, days)
      assert.equal(validPreview(q, owner, market, days), true)
      assert.equal(validReceipt(receipt(q), owner, q.terms), true)
    }
})
test('确认页只信任本人、对应市场、期限及 60 秒预览窗口', () => {
  const q = preview(),
    terms = q.terms
  for (const diff of [
    { market: 'spot' },
    { days: 2 },
    { days: '7' },
    { owner: 'other' },
    { previewMs: t - 1 },
    { expiresMs: t + 60001 },
    { market: 'margin' }
  ])
    assert.equal(validTerms({ ...terms, ...diff }, owner), false)
  for (const diff of [{ serverMs: t + 1 }, { stamp: '' }, { stamp: '*'.repeat(64) }, { items: [order] }])
    assert.equal(validPreview({ ...q, ...diff }, owner, 'futures', 7), false)
  assert.equal(validPreview(q, 'another', 'futures', 7), false)
  assert.equal(validPreview(q, owner, 'margin', 7), false)
  assert.equal(validPreview(q, owner, 'futures', 1), false)
  const margin = preview('margin')
  for (const k of [{ orders: 1 }, { conditions: 1 }, { release: '0.01' }, { fingerprint: '0'.repeat(64) }]) {
    const bad = structuredClone(margin)
    Object.assign(bad.terms.impact, k)
    assert.equal(validPreview(bad, owner, 'margin', 7), false)
  }
})
test('核对撤单明细的标的、方向、状态、精度及待触发条件单的零冻结', () => {
  assert.ok(validLine({ ...condition, state: 'armed' }))
  for (const diff of [
    { state: 'filled' },
    { kind: 'close' },
    { side: 'long' },
    { symbol: 'usd' },
    { id: 7 },
    { price: '0' },
    { quantity: '0' },
    { held: '1.000000001' },
    { held: -1 },
    { price: '1e7' }
  ])
    assert.equal(validLine({ ...order, ...diff }), false)
  for (const diff of [{ state: 'open' }, { held: '1' }])
    assert.equal(validLine({ ...condition, ...diff }), false)
})
test('逐项核对序列和摘要，金额相同也不能替换订单或重排明细', () => {
  const {
    terms: { impact },
    items
  } = preview()
  const reordered = items.map((v) => Object.fromEntries(Object.entries(v).reverse()))
  assert.ok(matches(reordered, impact))
  for (const rows of [
    [condition, order],
    [order, { ...condition, id: uuid(1) }],
    [order, { ...condition, id: uuid(7) }],
    [{ ...order, quantity: '0.99' }, condition]
  ])
    assert.equal(matches(rows, impact), false)
  for (const diff of [
    { orders: 2, conditions: 0 },
    { release: '20.00000001' },
    { fingerprint: 'f'.repeat(64) }
  ])
    assert.equal(matches(items, { ...impact, ...diff }), false)
  const rows = [
    { ...order, held: '0.1' },
    { ...order, held: '0.2', id: uuid(2) }
  ]
  assert.ok(
    matches(rows, { orders: 2, conditions: 0, release: '0.3', fingerprint: sha256(JSON.stringify(rows)) })
  )
})
test('掉线恢复只核实本人的原业务请求，回执须匹配给出的预览', () => {
  const q = preview(),
    body = coolingBody(q)
  assert.deepEqual(body, { kind: 'trade_cooling', terms: q.terms, stamp: q.stamp })
  const pending = { owner, body, key: 'key', nonce: uuid(7) }
  assert.ok(validPending(pending, owner))
  for (const diff of [
    { nonce: 'x' },
    { owner: 'other' },
    { body: { ...body, stamp: 'bad' } },
    { body: { ...body, kind: 'order' } }
  ])
    assert.equal(validPending({ ...pending, ...diff }, owner), false)
  const r = receipt(q)
  for (const diff of [
    { movement: null },
    { movement: '0' },
    { untilMs: r.untilMs - 1 },
    { owner: 'other' },
    { impact: { ...r.impact, release: '21' } },
    { startedMs: t + 60000, untilMs: t + 60000 + 7 * day }
  ])
    assert.equal(validReceipt({ ...r, ...diff }, owner, q.terms), false)
  assert.equal(validReceipt({ ...receipt(preview('margin')), movement: '88' }, owner), false)
})
test('活动状态与历史归本人，过期、越权、游标错误及重复序号拦截', () => {
  const r = receipt(),
    rows = Array.from({ length: 20 }, (_, i) => ({
      ...r,
      id: uuid(i + 1),
      seq: String(BigInt(r.seq) - BigInt(i))
    }))
  const active = { serverMs: t + 2, futures: r, margin: null }
  const page = { scope: 'mine', owner, serverMs: t + 2, active, items: rows, next: rows.at(-1).seq }
  assert.equal(validPage(page, owner), true)
  for (const diff of [
    { active: { ...active, serverMs: r.untilMs } },
    { scope: 'platform' },
    { owner: 'other' },
    { next: r.seq },
    { items: [r, r], next: null },
    { items: [...rows, r], next: null }
  ])
    assert.equal(validPage({ ...page, ...diff }, owner), false)
})
test('客服引用使用期间编号和天数，避免把期限当成资金', () => {
  const key = receiptFromRoute({ receiptType: 'trade_cooling', reference: uuid(5) })
  assert.deepEqual(key, { type: 'trade_cooling', id: uuid(5) })
  assert.equal(receiptNames[key.type], '交易冷静期凭证')
  assert.equal(receiptQuantity({ key, state: 'margin', amount: '7' }), '杠杆借款 · 7 天')
  assert.equal(receiptQuantity({ key, state: 'futures', amount: '3' }), '合约开仓 · 3 天')
})
