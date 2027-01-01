import { test } from 'node:test'
import assert from 'node:assert/strict'
import {
  validReport,
  validEntries,
  monthRange,
  calendar,
  validWindow,
  timestamp,
  bars,
  compact,
  url
} from '../utils/futuresPnl.js'
import { receiptNames, receiptQuantity, receiptFromRoute } from '../utils/support.js'

const owner = 'customer'
const at = Date.UTC(2024, 1, 29, 16) / 1000
const day = '2024-03-01'
const q = { asset: 'USDT', zone: 'UTC+8', period: 'month' }
const snapshot = '9007199254740993.' + 'ab'.repeat(32)
function report() {
  const totals = {
    opening: '0',
    inflow: '200',
    outflow: '100',
    netTransfer: '100',
    closing: '102.9285',
    free: '102.9285',
    held: '0',
    settled: '3',
    commission: '0.0715',
    insurance: '0',
    fundingIn: '0',
    fundingOut: '0',
    released: '13.05',
    reserved: '10.05',
    incomeCount: 3,
    transferCount: 2,
    marginCount: 4,
    pnl: '2.9285',
    returnPct: '1.46425'
  }
  return {
    owner,
    at,
    start: day,
    end: day,
    today: day,
    asset: 'USDT',
    zone: 'UTC+8',
    totals,
    days: [{ ...totals, day, snapshot, cumulative: '2.9285' }],
    profitDays: 1,
    lossDays: 0,
    flatDays: 0,
    activeDays: 1
  }
}
test('同一秒在 UTC 和北京对应闰年二月末及三月初，月份从周一排到周日', () => {
  assert.equal(timestamp(at, 'UTC'), '2024-02-29 16:00:00')
  assert.equal(timestamp(at, 'UTC+8'), '2024-03-01 00:00:00')
  assert.deepEqual(monthRange(day, -1, day), { start: '2024-02-01', end: '2024-02-29' })
  assert.equal(monthRange(day, 1, day), null)
  assert.deepEqual(monthRange('2023-12-21', 1, day), { start: '2024-01-01', end: '2024-01-31' })
  const cells = calendar(report())
  assert.equal(cells.length, 35)
  assert.equal(cells[4].row.day, day)
  assert.equal(cells[34].n, 31)
  assert.equal(cells[5].row, undefined)
  assert.equal(calendar({ start: '2026-11-01', days: [] }).length, 42)
  assert.equal(calendar({ start: '2021-02-01', days: [] }).length, 28)
})
test('包含起止两日，拒绝无效日期、未来和超长区间', () => {
  assert.ok(validWindow('2023-12-01', day, day))
  for (const s of ['2023-11-30', '2024-02-30', '2024-3-1', '2024-03-02'])
    assert.equal(validWindow(s, day, day), false)
  assert.equal(validWindow(day, '2024-03-02', day), false)
})
test('核对日结与钱包，拒绝错账、跨账户、跨账期和时区', () => {
  const r = report()
  assert.ok(validReport(r, owner, q))
  assert.ok(validReport(r, owner, { ...q, period: undefined, start: day, end: day }))
  assert.equal(validReport(r, 'another', q), false)
  for (const change of [{ period: '7d' }, { asset: 'BNB' }, { zone: 'UTC' }])
    assert.equal(validReport(r, owner, { ...q, ...change }), false)
  for (const field of Object.keys(r.totals)) {
    const other = report()
    other.days[0][field] = typeof other.totals[field] === 'number' ? 20 : '0.00000001'
    assert.equal(validReport(other, owner, q), false, field)
  }
  for (const bad of [
    { pnl: '2.928500001' },
    { day: '2024-02-29' },
    { snapshot: null },
    { inflow: 200 },
    { cumulative: '8.2' }
  ]) {
    const other = report()
    Object.assign(other.days[0], bad)
    assert.equal(validReport(other, owner, q), false)
  }
})
test('零本金没有收益率，资金费从 3 个最小单位扣掉 2 个时收益率朝零截断', () => {
  const r = report()
  const z = {
    opening: '0',
    inflow: '0',
    outflow: '0',
    netTransfer: '0',
    closing: '0',
    free: '0',
    held: '0',
    settled: '0',
    commission: '0',
    insurance: '0',
    fundingIn: '0',
    fundingOut: '0',
    released: '0',
    reserved: '0',
    incomeCount: 0,
    transferCount: 0,
    marginCount: 0,
    pnl: '0',
    returnPct: null
  }
  Object.assign(r, {
    totals: z,
    profitDays: 0,
    activeDays: 0,
    flatDays: 1,
    days: [{ ...z, day, snapshot: null, cumulative: '0' }]
  })
  assert.ok(validReport(r, owner, q))
  const one = {
    ...z,
    opening: '0.00000003',
    closing: '0.00000001',
    held: '0.00000001',
    fundingOut: '0.00000002',
    pnl: '-0.00000002',
    incomeCount: 1,
    returnPct: '-66.66666666'
  }
  Object.assign(r, {
    totals: one,
    activeDays: 1,
    lossDays: 1,
    flatDays: 0,
    days: [{ ...one, day, cumulative: one.pnl, snapshot }]
  })
  assert.ok(validReport(r, owner, q))
})
test('流水序号超过安全整数仍能精确分页，不接受重复、其他日期、错误金额及错类记录', () => {
  const request = { snapshot, day, asset: 'USDT', zone: 'UTC+8', category: 'income' }
  const item = {
    seq: '9007199254740993',
    amount: '3',
    ref: 'settle',
    symbol: 'SOL',
    order: null,
    liquidation: null,
    reason: '逐仓合约盈亏结算',
    category: 'settlement',
    created: at,
    free: '192',
    held: '13',
    freeDelta: '0',
    heldDelta: '3'
  }
  const previous = { ...item, seq: '9007199254740992' }
  const r = { ...request, owner, items: [item, previous], next: previous.seq }
  assert.ok(validEntries(r, owner, request))
  for (const v of [
    { seq: item.seq },
    { created: at - 1 },
    { amount: '2' },
    { held: '-1' },
    { ref: '' },
    { category: 'transfer' },
    { seq: '9007199254740994' }
  ]) {
    assert.equal(
      validEntries({ ...r, items: [item, { ...previous, ...v }], next: null }, owner, request),
      false
    )
  }
  assert.equal(validEntries(r, owner, { ...request, before: item.seq }), false)
  assert.equal(validEntries(r, 'another', request), false)
  assert.equal(validEntries({ ...r, next: item.seq }, owner, request), false)
  assert.match(url('/entries', request), /zone=UTC%2B8/)
})
test('日柱、累计图和日历金额保留方向，单侧走势显示实际极值', () => {
  const d = [
    { pnl: '3', cumulative: '3' },
    { pnl: '-2', cumulative: '1' }
  ]
  const a = bars(d, 'pnl'),
    b = bars(d, 'cumulative')
  assert.equal(a.zero, 40)
  assert.equal(a.points[0].bottom, 40)
  assert.equal(a.points[1].bottom, 0)
  assert.equal(b.low, '1')
  assert.equal(b.high, '3')
  assert.equal(b.zero, 0)
  assert.equal(bars([{ pnl: '0' }], 'pnl').zero, 50)
  assert.deepEqual(['-3.0685', '2.9285', '0', '0.000004', '1299'].map(compact), [
    '-3.07',
    '+2.93',
    '0',
    '+<.01',
    '+1.2K'
  ])
})
test('合约收支凭证选择保留原方向和原始编号', () => {
  const key = receiptFromRoute({ receiptType: 'futures_income', reference: '9007199254740993' })
  assert.equal(receiptNames[key.type], '合约收支凭证')
  assert.equal(key.id, '9007199254740993')
  assert.equal(receiptQuantity({ key, state: 'income', amount: '3', asset: 'USDT' }), '+3 USDT')
  assert.equal(receiptQuantity({ key, state: 'expense', amount: '-0.001', asset: 'BNB' }), '-0.001 BNB')
})
