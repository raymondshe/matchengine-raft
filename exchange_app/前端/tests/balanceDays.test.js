import test from 'node:test'
import assert from 'node:assert/strict'
import { validDays, validDayEntries, balanceLine, delta, path } from '../utils/balanceDays.js'

const owner = 'client'
const query = { asset: 'USDT', zone: 'UTC+8', start: '2024-02-29', end: '2024-03-01' }
const pin = '100.' + 'c'.repeat(64)
const stamp = Date.parse('2024-02-29T16:00:00Z') / 1000
const base = { owner, actor: owner, scope: 'mine', wallet: null, asset: 'USDT', zone: 'UTC+8' }
const cash = (free, held = '0', total = free) => ({ free, held, total })
function report() {
  return {
    ...base,
    start: query.start,
    end: query.end,
    today: query.end,
    asOf: stamp,
    wallets: ['funding', 'spot'],
    opening: cash('50'),
    items: [
      { day: query.start, count: 0, balance: cash('50'), delta: cash('0'), snapshot: null },
      {
        day: query.end,
        count: 3,
        balance: cash('20', '30', '50'),
        delta: cash('-30', '30', '0'),
        snapshot: pin
      }
    ]
  }
}
test('原币余额在闰日、跨时区和月首按服务器日期验证', () => {
  const r = report()
  assert.ok(validDays(r, owner, query))
  assert.equal(validDays({ ...r, zone: 'UTC' }, owner, { ...query, zone: 'UTC' }), false)
  assert.equal(validDays(r, owner, { ...query, period: '7d' }), false)
  const march = { ...r, start: query.end, items: r.items.slice(1) }
  assert.ok(validDays(march, owner, { asset: 'USDT', zone: 'UTC+8', period: 'month' }))
  assert.equal(validDays({ ...r, items: r.items.slice().reverse() }, owner, query), false)
  assert.equal(validDays({ ...r, asOf: r.asOf - 1 }, owner, query), false)
})
test('只接受本人的钱包与日期，隐藏余额后的错误请求不会验证通过', () => {
  const r = report()
  for (const diff of [
    { scope: 'platform' },
    { owner: 'a' },
    { wallet: 'spot' },
    { wallets: ['funding', 'funding'] },
    { actor: 'a' },
    { asset: 'XLAN' }
  ])
    assert.equal(validDays({ ...r, ...diff }, owner, query), false)
  assert.equal(validDays(null, owner, query), false)
  assert.equal(validDays(r, '', query), false)
  assert.equal(validDays(r, owner, { ...query, wallet: 'spot' }), false)
})
test('原币总量按可用与冻结逐日复算，逐笔冻结不会产生额外收入', () => {
  for (const f of [
    (r) => (r.opening.free = '51'),
    (r) => (r.items[0].delta = cash('1')),
    (r) => (r.items[0].snapshot = pin),
    (r) => (r.items[1].balance.held = '32'),
    (r) => (r.items[1].delta = cash('0')),
    (r) => (r.items[1].delta.free = '-30.000000001'),
    (r) => (r.items[1].snapshot = null),
    (r) => (r.items[1].count = -1)
  ]) {
    const r = report()
    f(r)
    assert.ok(!validDays(r, owner, query))
  }
  const r = report()
  assert.deepEqual(balanceLine(r, 'total'), { low: '50', high: '50', values: [0.5, 0.5, 0.5] })
  assert.deepEqual(balanceLine(r, 'held').values, [0, 0, 1])
  assert.deepEqual(balanceLine(r, 'free').values, [1, 1, 0])
})
test('高余额下的最小精度变化能呈现在曲线上', () => {
  const r = report()
  r.opening = cash('99999999999.00000001')
  r.items[0].balance = cash('99999999999.00000001')
  r.items[1].balance = cash('99999999999.00000002')
  r.items[1].delta = cash('0.00000001')
  assert.ok(validDays(r, owner, query))
  const plot = balanceLine(r, 'total')
  assert.equal(delta(plot.high, plot.low), '0.00000001')
  assert.deepEqual(plot.values, [0, 0, 1])
})
const detail = { asset: 'USDT', snapshot: pin, zone: 'UTC+8', day: query.end }
const make = (n) => ({
  seq: String(n),
  wallet: 'spot',
  asset: 'USDT',
  ref: 'original',
  reason: '账户划入',
  created: stamp,
  free_after: '50',
  held_after: '0',
  free_delta: '2',
  held_delta: '0'
})
const rowPage = () => ({ ...base, ...detail, items: [make(100), make(97)], next: null })
test('单日流水拒绝拼接错误币种、过期分页与错日期的记录', () => {
  const page = rowPage()
  assert.ok(validDayEntries(page, owner, detail, 0, 2))
  for (const diff of [
    { asset: 'ETH' },
    { seq: '101' },
    { seq: '97' },
    { created: stamp - 1 },
    { free_after: '1' },
    { held_after: '-1' },
    { wallet: 'other' }
  ]) {
    const r = rowPage()
    Object.assign(r.items[0], diff)
    assert.equal(validDayEntries(r, owner, detail, 0, 2), false)
  }
  for (const diff of [
    { snapshot: '' },
    { day: '2024-02-29' },
    { owner: 'other' },
    { wallet: 'spot' },
    { next: '97' }
  ])
    assert.equal(validDayEntries({ ...page, ...diff }, owner, detail, 0, 2), false)
  assert.match(path({ ...detail, wallet: 'margin:ETH' }, true), /zone=UTC%2B8.*wallet=margin%3AETH/)
})
test('历史曲线的日期分页按原有笔数和倒序游标核验', () => {
  const page = { ...rowPage(), items: Array.from({ length: 20 }, (_, i) => make(100 - i)), next: '81' }
  assert.ok(validDayEntries(page, owner, detail, 0, 21))
  assert.ok(!validDayEntries(page, owner, detail, 0, 20))
  const tail = { ...page, items: [make(79)], next: null }
  assert.ok(validDayEntries(tail, owner, detail, 1, 21))
  assert.ok(!validDayEntries(tail, owner, detail, 1, 22))
  assert.ok(!validDayEntries(tail, owner, detail, 0, 1))
})
