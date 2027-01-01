import Decimal from 'decimal.js'
import { bucketStart } from './chart.js'

export const spotTrailFilter = {
  filterType: 'TRAILING_DELTA',
  minTrailingAboveDelta: 10,
  maxTrailingAboveDelta: 2000,
  minTrailingBelowDelta: 10,
  maxTrailingBelowDelta: 2000
}
export const hasTrail = (body) =>
  ['takeProfit', 'stopLoss'].some((k) => body?.[k]?.trailingDelta !== undefined)
export const trailPercent = (delta) => new Decimal(delta).div(100).toFixed()
export function trailRange(filter, side, leg) {
  if (filter?.filterType !== 'TRAILING_DELTA') return null
  const part = (side === 'sell') === (leg === 'takeProfit') ? 'Above' : 'Below'
  const min = filter['minTrailing' + part + 'Delta'],
    max = filter['maxTrailing' + part + 'Delta']
  return Number.isInteger(min) && Number.isInteger(max) && min > 0 && max >= min && max < 10000
    ? { min, max }
    : null
}
export function trailingDelta(raw, filter, side, leg) {
  const range = trailRange(filter, side, leg)
  if (!range || !/^(?:\d{1,2}(?:\.\d{1,2})?|\.\d{1,2})$/.test(String(raw)))
    throw Error('请输入有效的跟踪幅度，最多两位小数')
  const value = new Decimal(raw).times(100).toNumber()
  if (value < range.min || value > range.max)
    throw Error('跟踪幅度须在 ' + trailPercent(range.min) + '% 至 ' + trailPercent(range.max) + '% 之间')
  return value
}
export function matchesTrailAck(body, proof) {
  if (!hasTrail(body)) return proof === undefined
  if (
    !proof ||
    typeof proof !== 'object' ||
    Array.isArray(proof) ||
    Object.keys(proof).some((k) => !['takeProfit', 'stopLoss'].includes(k))
  )
    return false
  return ['takeProfit', 'stopLoss'].every((k) =>
    body[k]?.trailingDelta === undefined
      ? proof[k] === undefined
      : proof[k]?.trailingDelta === body[k].trailingDelta &&
        proof[k]?.activationPrice === (body[k].trigger ?? null)
  )
}
const seq = (s) =>
  typeof s === 'string' && /^[1-9]\d{0,18}$/.test(s) && (s.length < 19 || s <= '9223372036854775807')
const cmp = (a, b) => a.length - b.length || (a < b ? -1 : a > b ? 1 : 0)
const price = (p) =>
  typeof p === 'string' &&
  /^(?:0|[1-9]\d{0,9})(?:\.\d{1,2})?$/.test(p) &&
  new Decimal(p).gt(0) &&
  new Decimal(p).lte(1e9)
const event = (p, after) =>
  p &&
  seq(p.seq) &&
  cmp(p.seq, after) > 0 &&
  Number.isSafeInteger(p.atMs) &&
  p.atMs >= 1230768000000 &&
  price(p.price)

export function checkedTrail(row, key) {
  const t = row?.trailing?.[key],
    leg = row?.[key]
  if (
    !t ||
    !leg ||
    !['takeProfit', 'stopLoss'].includes(key) ||
    !['buy', 'sell'].includes(row.side) ||
    !['market', 'limit'].includes(leg.execution) ||
    !seq(row.referenceSeq) ||
    !Number.isSafeInteger(row.referenceAt) ||
    !Number.isInteger(t.trailingDelta) ||
    t.trailingDelta <= 0 ||
    t.trailingDelta >= 10000 ||
    t.trailingDelta !== leg.trailingDelta ||
    t.activationPrice !== (leg.trigger ?? null) ||
    (t.activationPrice !== null && !price(t.activationPrice)) ||
    !['waiting', 'tracking', 'ended', 'triggered'].includes(t.status)
  )
    return null
  const live = row.state === 'armed',
    sell = row.side === 'sell'
  if (
    live !== ['waiting', 'tracking'].includes(t.status) ||
    (t.status === 'triggered') !== (row.winner === key)
  )
    return null
  if (t.start === null)
    return t.extreme === null &&
      t.crossing === null &&
      t.stopPrice === null &&
      ['waiting', 'ended'].includes(t.status)
      ? t
      : null
  if (
    t.status === 'waiting' ||
    !event(t.start, row.referenceSeq) ||
    !event(t.extreme, row.referenceSeq) ||
    t.start.atMs < row.referenceAt ||
    cmp(t.extreme.seq, t.start.seq) < 0 ||
    t.extreme.atMs < t.start.atMs ||
    (t.extreme.seq === t.start.seq &&
      (t.start.price !== t.extreme.price || t.start.atMs !== t.extreme.atMs))
  )
    return null
  const initial = new Decimal(t.start.price),
    best = new Decimal(t.extreme.price),
    upper = sell === (key === 'takeProfit')
  if (t.activationPrice && (upper ? initial.lt(t.activationPrice) : initial.gt(t.activationPrice)))
    return null
  if (sell ? best.lt(initial) : best.gt(initial)) return null
  const line = best.times(10000 + (sell ? -t.trailingDelta : t.trailingDelta)).div(10000)
  if (t.stopPrice !== line.toFixed()) return null
  if (t.crossing === null) return t.status !== 'triggered' ? t : null
  if (
    live ||
    !event(t.crossing, t.extreme.seq) ||
    t.crossing.atMs < t.extreme.atMs ||
    t.crossing.seq !== row.observedSeq ||
    t.crossing.atMs !== row.observedAt ||
    t.crossing.price !== row.observedPrice ||
    (sell ? line.lt(t.crossing.price) : line.gt(t.crossing.price))
  )
    return null
  return t
}
export function trailChartPoints(row) {
  const points = []
  for (const key of ['takeProfit', 'stopLoss']) {
    const t = checkedTrail(row, key)
    if (!t?.start) continue
    const prefix = key === 'takeProfit' ? '止盈' : '止损'
    function add(kind, name, event, amount, from, windowLabel) {
      points.push({
        key: key + '-' + kind,
        label: prefix + name,
        point: {
          source: 'venue-spot',
          symbol: row.symbol + 'USDT',
          interval: '1m',
          field: 'cursor',
          eventKind: 'spot-trailing',
          legKey: key,
          trailEvent: kind,
          side: row.side,
          delta: t.trailingDelta,
          startFill: t.start.seq,
          startTime: t.start.atMs,
          basis: kind === 'line' ? t.extreme.price : event.price,
          eventTime: event.atMs,
          openTime: Math.floor(event.atMs / 60000) * 60000,
          price: amount,
          fill: event.seq,
          label: prefix + name,
          windowStart: from,
          windowLabel
        }
      })
    }
    add('start', '开始跟踪', t.start, t.start.price, row.createdAt, '设单至开始跟踪')
    add(
      'extreme',
      row.side === 'sell' ? '跟踪最高价' : '跟踪最低价',
      t.extreme,
      t.extreme.price,
      t.start.atMs,
      '开始跟踪至极值'
    )
    add(
      'line',
      '回调触发线',
      t.crossing || t.extreme,
      t.stopPrice,
      t.start.atMs,
      t.crossing ? '开始跟踪至回调' : '开始跟踪至极值'
    )
  }
  return points
}

// A callback line may lie between two tradable ticks. Keep it as a chart annotation.
export function validTrailChartPoint(p, symbol) {
  if (
    !p ||
    p.eventKind !== 'spot-trailing' ||
    p.source !== 'venue-spot' ||
    p.symbol !== symbol ||
    !['BTCUSDT', 'ETHUSDT', 'BNBUSDT', 'SOLUSDT'].includes(symbol) ||
    p.interval !== '1m' ||
    p.field !== 'cursor' ||
    !['takeProfit', 'stopLoss'].includes(p.legKey) ||
    !seq(p.startFill) ||
    !seq(p.fill) ||
    cmp(p.fill, p.startFill) < 0 ||
    !Number.isSafeInteger(p.startTime) ||
    p.startTime < 1230768000000 ||
    !Number.isSafeInteger(p.eventTime) ||
    p.eventTime < p.startTime ||
    (p.fill === p.startFill && p.eventTime !== p.startTime) ||
    (p.trailEvent === 'start' && p.fill !== p.startFill) ||
    p.openTime !== Math.floor(p.eventTime / 60000) * 60000 ||
    !['buy', 'sell'].includes(p.side) ||
    !Number.isInteger(p.delta) ||
    p.delta <= 0 ||
    p.delta >= 10000 ||
    !price(p.basis)
  )
    return false
  if (p.trailEvent === 'line')
    return (
      p.price ===
      new Decimal(p.basis)
        .times(10000 + (p.side === 'sell' ? -p.delta : p.delta))
        .div(10000)
        .toFixed()
    )
  return ['start', 'extreme'].includes(p.trailEvent) && p.price === p.basis
}

export function sameTrailSeries(previous, next, symbol) {
  if (
    !validTrailChartPoint(previous, symbol) ||
    !validTrailChartPoint(next, symbol) ||
    previous.legKey !== next.legKey ||
    previous.trailEvent !== next.trailEvent ||
    previous.side !== next.side ||
    previous.delta !== next.delta ||
    previous.startFill !== next.startFill ||
    previous.startTime !== next.startTime
  )
    return false
  if (next.fill === previous.fill)
    return next.eventTime === previous.eventTime && next.basis === previous.basis
  if (cmp(next.fill, previous.fill) < 0 || next.eventTime < previous.eventTime) return false
  const movement = new Decimal(next.basis).cmp(previous.basis)
  return (
    (next.side === 'buy' ? movement < 0 : movement > 0) || (movement === 0 && next.trailEvent === 'line')
  )
}

export function trailLocateLabel(point, source, frame, viewport) {
  if (
    source === point.source &&
    viewport?.count > 0 &&
    Number.isSafeInteger(viewport.from) &&
    Number.isSafeInteger(viewport.to)
  ) {
    const candle = bucketStart(point.eventTime, frame)
    if (candle < viewport.from) return '定位左侧跟踪成交'
    if (candle > viewport.to) return '定位右侧跟踪成交'
  }
  return '定位跟踪成交'
}
