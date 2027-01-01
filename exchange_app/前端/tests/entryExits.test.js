import test from 'node:test'
import assert from 'node:assert/strict'
import { entryTerms, entryAck, entryChartSamples } from '../utils/entryExits.js'
import { matchesTradingAck } from '../utils/tradingRequests.js'
const now = 1740000000137,
  order = {
    kind: 'perp_entry_order',
    symbol: 'SOL',
    side: 'buy',
    quantity: '0.5',
    leverage: 5,
    feeRevision: '7'
  }
const plan = {
  id: 'ord',
  owner: 'customer',
  side: 'long',
  symbol: 'SOL',
  state: 'armed',
  workingType: 'mark',
  quantity: '0.5',
  feeRevision: '7',
  reference: '100',
  takeProfit: '105',
  stopLoss: '95',
  attempts: []
}
test('offset, ROI and quote PnL resolve to explicit tick prices before signing', () => {
  for (const [mode, value] of [
    ['price', '105'],
    ['offset', '5'],
    ['roi', '25'],
    ['pnl', '2.5']
  ]) {
    assert.equal(entryTerms({ source: 'mark', mode, takeProfit: value }, order, '100').takeProfit, '105')
  }
  assert.deepEqual(
    entryTerms(
      { source: 'contract', mode: 'offset', takeProfit: '.001', stopLoss: '.001' },
      { ...order, side: 'sell' },
      '100'
    ),
    { workingType: 'contract', takeProfit: '99.99', stopLoss: '100.01' }
  )
  assert.throws(() => entryTerms({ source: 'mark', mode: 'price', takeProfit: '100' }, order, '100'))
  assert.throws(() => entryTerms({ source: 'mark', mode: 'price', stopLoss: '99.999' }, order, '100'))
})
test('recovery checks owner, amount, trigger prices, source and fee authority', () => {
  const body = { ...order, entryExit: { workingType: 'mark', takeProfit: '105.00', stopLoss: '95' } }
  const ack = { id: 'ord', state: 'open', filled: '0', remaining: '0.5', entryExit: plan }
  assert.ok(matchesTradingAck(body, ack, 'customer'))
  for (const patch of [
    { owner: 'other' },
    { quantity: '5' },
    { takeProfit: '105.01' },
    { stopLoss: null },
    { feeRevision: '8' },
    { side: 'short' },
    { workingType: 'contract' }
  ])
    assert.equal(entryAck(body, { ...ack, entryExit: { ...plan, ...patch } }, 'customer'), false)
  assert.equal(matchesTradingAck(body, { ...ack, entryExit: null }, 'customer'), false)
})
test('activation, mark threshold and actual observation keep their mechanisms and millisecond time', () => {
  const sample = { leg: 'stopLoss', price: '94.99999998', atMs: now + 411, fillSeq: null }
  const points = entryChartSamples({
    ...plan,
    createdMs: now - 200,
    activation: { fillSeq: '26', atMs: now, price: '100' },
    attempts: [sample]
  }).map((s) => s.point)
  assert.deepEqual(
    points.map((p) => [p.source, p.price, p.eventTime, p.sampleSeq]),
    [
      ['venue-mark', '94.99999998', now + 411, null],
      ['venue-mark', '95', now + 411, null],
      ['venue-perp', '100', now, '26']
    ]
  )
  assert.equal(points[0].windowStart, now)
})

import { customEventWindow } from '../utils/spotConditions.js'
import { shiftCalendarMonths } from '../utils/chart.js'
test('asymmetric event dates keep the local month-end, leap year, time and independent sides', () => {
  const at = Date.parse('2024-03-30T16:30:08.123Z'),
    p = { eventTime: at, source: 'venue-perp' }
  const later = Date.parse('2025-01-01T00:00:00Z')
  const month = customEventWindow(p, '1', '2', 'month', 'Asia/Shanghai', later)
  assert.equal(month.start, Date.parse('2024-02-28T16:30:08Z'))
  assert.equal(month.end, Date.parse('2024-05-30T16:30:08.123Z'))
  assert.equal(
    shiftCalendarMonths(Date.parse('2024-02-29T23:30:00Z'), 12, 'UTC'),
    Date.parse('2025-02-28T23:30:00Z')
  )
  assert.equal(customEventWindow(p, '0', '8', 'hour', 'UTC', at + 15000).end, at + 15000)
  assert.equal(
    customEventWindow(p, '3', '0', 'hour', 'UTC', later).start,
    Math.floor((at - 10800000) / 1000) * 1000
  )
  for (const [a, b] of [
    ['0', '0'],
    ['-1', '1'],
    ['1.5', '2'],
    ['', '5'],
    ['99999', '1']
  ])
    assert.equal(customEventWindow(p, a, b, 'hour', 'UTC', later), null)
})
