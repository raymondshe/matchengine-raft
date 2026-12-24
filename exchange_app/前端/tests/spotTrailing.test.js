import test from 'node:test'
import assert from 'node:assert/strict'
import { conditionTicket, newCondition, followUpTerms, conditionWindow } from '../utils/spotConditions.js'
import {
  checkedTrail,
  trailChartPoints,
  validTrailChartPoint,
  spotTrailFilter,
  trailRange,
  trailingDelta,
  matchesTrailAck,
  sameTrailSeries,
  trailLocateLabel
} from '../utils/spotTrailing.js'
import { referenceForFrame, validOrigin } from '../utils/orderTicket.js'
import { matchesMarginCondition } from '../utils/marginConditions.js'
import { matchesTradingAck } from '../utils/tradingRequests.js'
import { requestedSlots } from '../utils/orderLimits.js'

const at = 1777000000000
const event = (seq, price, dt) => ({ seq, price, atMs: at + dt })
const track = {
  trailingDelta: 100,
  activationPrice: null,
  status: 'triggered',
  start: event('11', '1990', 111),
  extreme: event('12', '1980.01', 712),
  stopPrice: '1999.8101',
  crossing: event('16', '2000', 4512)
}
const row = {
  symbol: 'ETH',
  side: 'buy',
  state: 'filled',
  referenceSeq: '8',
  createdAt: at,
  referenceAt: at - 500,
  observedSeq: '16',
  observedPrice: '2000',
  observedAt: at + 4512,
  winner: 'stopLoss',
  stopLoss: { execution: 'limit', price: '2002', trigger: null, trailingDelta: 100, timeInForce: 'GTC' },
  trailing: { stopLoss: track }
}
function form() {
  const draft = newCondition()
  draft.mode = 'stopLoss'
  draft.quantity = '.01'
  Object.assign(draft.stopLoss, { trailing: true, callbackRate: '1', price: '2010', trigger: '' })
  return draft
}
const make = (draft, opts = {}) =>
  conditionTicket({ draft, side: 'buy', symbol: 'ETH', wallet: 'spot', last: '2000', ...opts })
test('percentage maps to the directed venue filters and is sent in whole basis points', () => {
  const asym = { ...spotTrailFilter, minTrailingAboveDelta: 30, maxTrailingBelowDelta: 50 }
  assert.deepEqual(trailRange(asym, 'buy', 'stopLoss'), { min: 30, max: 2000 })
  assert.equal(trailingDelta('.31', asym, 'buy', 'stopLoss'), 31)
  assert.equal(trailingDelta('.50', asym, 'buy', 'takeProfit'), 50)
  for (const raw of ['0.001', '20.01', 0, '', NaN, '1e1'])
    assert.throws(() => trailingDelta(raw, spotTrailFilter, 'buy', 'stopLoss'))
  assert.throws(() => trailingDelta('.2', asym, 'sell', 'takeProfit'))
})
test('optional entry gate, both protections and peg reserve retain only the authorized price', () => {
  const d = form()
  let t = make(d)
  assert.equal(t.body.kind, 'spot_trailing_condition')
  assert.equal(t.body.stopLoss.trigger, undefined)
  assert.equal(t.body.stopLoss.trailingDelta, 100)
  d.stopLoss.pegMode = 'MARKET_PEG'
  d.stopLoss.pegRank = '2'
  t = make(d)
  assert.equal(t.body.stopLoss.price, undefined)
  assert.equal(t.reserved, '20')
  const received = {
    state: 'armed',
    asset: 'USDT',
    referencePrice: '2010',
    reserved: '20.1',
    pegLegs: {
      stopLoss: { pegPriceType: 'MARKET_PEG', pegOffsetValue: 1, pegOffsetType: 'PRICE_LEVEL' }
    },
    trailingLegs: { stopLoss: { trailingDelta: 100, activationPrice: null } }
  }
  assert.ok(matchesMarginCondition(received, t.body))
  assert.equal(matchesMarginCondition({ ...received, reserved: '20' }, t.body), false)
  assert.equal(matchesMarginCondition({ ...received, trailingLegs: {} }, t.body), false)
  d.stopLoss.trigger = '2020'
  t = make(d)
  assert.equal(t.reserved, '20.2')
  assert.equal(t.body.stopLoss.trigger, '2020')
  assert.equal(matchesTrailAck(t.body, received.trailingLegs), false)
  d.stopLoss.trigger = '1970'
  assert.throws(() => make(d))
  d.stopLoss.execution = 'market'
  d.stopLoss.pegMode = ''
  d.stopLoss.trigger = ''
  assert.equal(make(d).body.stopLoss.price, '2010')
})
test('working order lists prove the pending delta, funding and capacity on recovery', () => {
  const working = {
    venue: 'spot',
    symbol: 'ETH',
    side: 'buy',
    wallet: 'spot',
    price: '2000',
    quantity: '0.02',
    type: 'limit'
  }
  const d = form()
  d.stopLoss.trigger = '1890'
  d.stopLoss.price = '1850'
  const terms = followUpTerms(working, d, 'net')
  const b = { ...working, kind: 'spot_trailing_list', followUp: terms }
  const a = {
    id: 'work',
    state: 'open',
    filled: '0',
    remaining: '0.02',
    timeInForce: 'GTC',
    followUp: { id: 'work', owner: 'alice', ...terms }
  }
  assert.ok(matchesTradingAck(b, a, 'alice'))
  assert.deepEqual(requestedSlots(b), { orders: 2, algo: 1, lists: 1 })
  assert.equal(
    matchesTradingAck(
      b,
      { ...a, followUp: { ...a.followUp, stopLoss: { ...terms.stopLoss, trailingDelta: 200 } } },
      'alice'
    ),
    false
  )
  assert.equal(matchesTradingAck(b, a, 'bob'), false)
  assert.equal(newCondition({ stopLoss: terms.stopLoss }).stopLoss.callbackRate, '1')
})
test('activation, extreme and sub-tick callback line stay on their own dated trades', () => {
  assert.equal(checkedTrail(row, 'stopLoss'), track)
  const points = trailChartPoints(row)
  assert.deepEqual(
    points.map((x) => x.point.fill),
    ['11', '12', '16']
  )
  const p = points.at(-1).point
  assert.ok(validTrailChartPoint(p, 'ETHUSDT'))
  assert.equal(validOrigin(p, 'ETH'), false)
  assert.equal(p.price, '1999.8101')
  for (const frame of ['1s', '15m', '4h', '1w', '1M'])
    assert.equal(referenceForFrame(p, 'venue-spot', frame).eventTime, track.crossing.atMs)
  assert.equal(conditionWindow(p, 'life').label, '开始跟踪至回调')
  assert.equal(referenceForFrame(p, 'venue-perp', '1m'), null)
  assert.equal(validTrailChartPoint({ ...p, price: '2000' }, 'ETHUSDT'), false)
  const sell = {
    ...row,
    side: 'sell',
    winner: null,
    state: 'armed',
    trailing: {
      stopLoss: {
        ...track,
        status: 'tracking',
        extreme: event('12', '2020', 712),
        stopPrice: '1999.8',
        crossing: null
      }
    }
  }
  assert.equal(trailChartPoints(sell)[1].label, '止损跟踪最高价')
})
test('mismatched fill, gate, direction, ownership of winning leg and false crossings disappear from the graph', () => {
  for (const change of [
    { stopPrice: '1999.81' },
    { activationPrice: '2010' },
    { trailingDelta: 99 },
    { status: 'ended' },
    { extreme: event('7', '1980.01', 712) },
    { extreme: event('12', '2001', 712) },
    { crossing: event('17', '2000', 4512) },
    { crossing: event('16', '1999.80', 4512) }
  ])
    assert.equal(
      checkedTrail({ ...row, trailing: { stopLoss: { ...track, ...change } } }, 'stopLoss'),
      null
    )
  const waiting = {
    ...row,
    state: 'armed',
    winner: null,
    trailing: {
      stopLoss: {
        ...track,
        status: 'waiting',
        start: null,
        extreme: null,
        stopPrice: null,
        crossing: null
      }
    }
  }
  assert.ok(checkedTrail(waiting, 'stopLoss'))
  assert.deepEqual(trailChartPoints(waiting), [])
})
test('live markers keep the same track, move only to verified favorable extremes, then anchor the final reversal', () => {
  const armed = (best, stopPrice) => ({
    ...row,
    state: 'armed',
    winner: null,
    trailing: { stopLoss: { ...track, status: 'tracking', extreme: best, stopPrice, crossing: null } }
  })
  const symbol = 'ETHUSDT'
  const first = trailChartPoints(armed(track.start, '2009.9')).map((x) => x.point)
  const low = trailChartPoints(armed(track.extreme, track.stopPrice)).map((x) => x.point)
  const final = trailChartPoints(row).map((x) => x.point)
  assert.ok(sameTrailSeries(first[0], final[0], symbol))
  assert.ok(sameTrailSeries(first[1], low[1], symbol))
  assert.ok(sameTrailSeries(first[2], low[2], symbol))
  assert.ok(sameTrailSeries(low[2], final[2], symbol))
  assert.equal(referenceForFrame(final[2], 'venue-spot', '1s').eventTime, track.crossing.atMs)
  assert.equal(conditionWindow(final[2], 'life').label, '开始跟踪至回调')
  assert.equal(sameTrailSeries(low[2], first[2], symbol), false)
  for (const altered of [
    { legKey: 'takeProfit' },
    { side: 'sell' },
    { startFill: '10' },
    { startTime: at + 110 },
    { eventTime: at + 711 },
    { basis: '1980.02', price: '1999.8202' },
    { delta: 200, price: '2019.6102' }
  ]) {
    assert.equal(sameTrailSeries(low[2], { ...final[2], ...altered }, symbol), false)
  }
  assert.equal(sameTrailSeries(low[1], { ...low[1], fill: '13' }, symbol), false)
  assert.equal(validTrailChartPoint({ ...first[0], fill: '13' }, symbol), false)
})

test('the locate button follows the selected candle period and the left and right viewport edges', () => {
  const point = trailChartPoints(row)[2].point
  const candle = Math.floor(point.eventTime / 1000) * 1000
  const label = (from, to, frame = '1s', source = 'venue-spot') =>
    trailLocateLabel(point, source, frame, { from, to, count: 1 })
  assert.equal(label(candle - 5000, candle - 1000), '定位右侧跟踪成交')
  assert.equal(label(candle + 1000, candle + 5000), '定位左侧跟踪成交')
  assert.equal(label(candle, candle), '定位跟踪成交')
  assert.equal(label(point.openTime, point.openTime, '1m'), '定位跟踪成交')
  assert.equal(label(candle + 1000, candle + 5000, '1s', 'venue-perp'), '定位跟踪成交')
  assert.equal(trailLocateLabel(point, 'venue-spot', '1s', {}), '定位跟踪成交')
})
