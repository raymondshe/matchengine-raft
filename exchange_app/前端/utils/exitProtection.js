import Decimal from 'decimal.js'
import { bucketStart } from './chart.js'

export const validProtectionRule = (r) =>
  !!r &&
  typeof r.revision === 'string' &&
  /^(0|[1-9]\d*)$/.test(r.revision) &&
  Number.isInteger(r.bps) &&
  r.bps >= 1 &&
  r.bps <= 10000
const quote = (v) =>
  typeof v === 'string' && /^(\d+)(\.\d{1,8})?$/.test(v) && v.length <= 32 && new Decimal(v).gt(0)
const instant = (t) => Number.isSafeInteger(t) && t >= 1230768000000 && t < 253402300799000
const legs = { takeProfit: '止盈', stopLoss: '止损' }
export const percentLimit = (r) => new Decimal(r.bps).div(100).toFixed() + '%'
const absoluteGap = (s) => new Decimal(s.markPrice).minus(s.tradePrice).abs()
export function observedPercent(s) {
  const percent = absoluteGap(s).times(100).div(s.tradePrice)
  if (!percent.isZero() && percent.lt('0.0001')) return '<0.0001%'
  return percent.toDecimalPlaces(4).toFixed() + '%'
}
export function protectionRequest(rule) {
  if (!validProtectionRule(rule)) throw Error('价差保护规则待更新，请重新核对')
  return { priceProtect: true, ruleRevision: rule.revision }
}
export function validProtection(p) {
  const r = p.exitProtection
  if (r == null) return true
  if (
    !validProtectionRule(r) ||
    !Array.isArray(r.samples) ||
    r.samples.length > 4 ||
    p.strategy === 'trailing'
  )
    return false
  const seen = new Set()
  return r.samples.every((s) => {
    if (
      !s ||
      !Object.prototype.hasOwnProperty.call(legs, s.leg) ||
      !p[s.leg] ||
      !['mark', 'contract'].includes(s.source) ||
      typeof s.qualified !== 'boolean' ||
      !quote(s.markPrice) ||
      !quote(s.tradePrice) ||
      !instant(s.markMs) ||
      !instant(s.tradeMs) ||
      typeof s.fillSeq !== 'string' ||
      !/^[1-9]\d*$/.test(s.fillSeq)
    )
      return false
    const key = s.leg + s.qualified
    if (seen.has(key) || (!s.qualified && seen.has(s.leg + 'true'))) return false
    seen.add(key)
    const price = new Decimal(p.workingType === 'mark' ? s.markPrice : s.tradePrice)
    const threshold = p[s.leg].trigger ?? p[s.leg]
    const satisfies =
      (s.leg === 'takeProfit') === (p.side === 'long') ? price.gte(threshold) : price.lte(threshold)
    return (
      satisfies && s.qualified === absoluteGap(s).times(10000).lte(new Decimal(s.tradePrice).times(r.bps))
    )
  })
}
export function protectionChartSamples(p) {
  return (p.exitProtection?.samples || []).flatMap((s) => {
    const title = legs[s.leg] + (s.qualified ? '放行' : '暂缓')
    return [
      ['mark', s.markMs, s.markPrice, null, '标记价'],
      ['contract', s.tradeMs, s.tradePrice, s.fillSeq, '成交价']
    ].map(([source, time, price, seq, label]) => ({
      key: [s.leg, s.qualified, source].join('-'),
      title: title + '·' + label,
      point: {
        source: source === 'mark' ? 'venue-mark' : 'venue-perp',
        symbol: p.symbol + 'USDT',
        interval: '1m',
        field: 'cursor',
        eventKind: 'position-exit',
        eventTime: time,
        openTime: bucketStart(time, '1m'),
        sampleSeq: seq,
        price,
        label: title + '·' + label,
        windowStart: instant(p.createdMs) && p.createdMs <= time ? p.createdMs : null,
        windowLabel: '设单至核价'
      }
    }))
  })
}
