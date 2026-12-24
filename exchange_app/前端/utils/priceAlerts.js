import Decimal from 'decimal.js'
import { bucketStart, periodName } from './chart.js'
import { venueSymbols } from './venueMarkets.js'

export const alertConditions = {
  reaches: '价格达到',
  above: '价格向上触及',
  below: '价格向下触及',
  change_up: '较创建时上涨',
  change_down: '较创建时下跌',
  day_up: '24 小时涨幅达到',
  day_down: '24 小时跌幅达到'
}
export const alertFrequencies = { once: '仅一次', repeat: '每次穿越', daily: '每 24 小时最多一次' }
export const alertStates = { active: '监测中', fired: '已触发', cancelled: '已取消', expired: '已到期' }
export const alertSources = {
  spot: '币安公开现货',
  mark: '币安公开标记价',
  'venue-spot': '本站现货成交',
  'venue-perp': '本站合约成交',
  'venue-mark': '合约风控标记价',
  'venue-index': '永续指数价',
  'venue-margin-mark': '逐仓参考价'
}
const own = (obj, key) => Object.prototype.hasOwnProperty.call(obj, key)
const positive = (x) =>
  typeof x === 'string' &&
  /^(?:\d+\.?\d{0,8}|\.\d{1,8})$/.test(x) &&
  new Decimal(x).gt(0) &&
  new Decimal(x).lte('1000000000')
const signed = (x) => typeof x === 'string' && /^-?\d+(?:\.\d{1,8})?$/.test(x)
const integer = (x) => typeof x === 'string' && /^\d+$/.test(x)
const validTime = (t) => Number.isSafeInteger(t) && t >= 1230739200000
export const isPercentAlert = (c) => c.startsWith('change_') || c.startsWith('day_')
export const alertMetric = (c) => (c.startsWith('day_') ? 'day' : 'price')
export const alertQuoteUnit = (symbol) => ['USDT', 'USDC', 'BTC'].find((s) => symbol?.endsWith(s)) || ''
export const freshAlertDraft = (value = '') => ({ condition: 'above', value, frequency: 'once' })
export function alertPrice(value) {
  if (
    (typeof value !== 'number' && typeof value !== 'string') ||
    !/^(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?$/i.test(String(value))
  )
    return ''
  const n = new Decimal(value).toDecimalPlaces(8, Decimal.ROUND_HALF_UP)
  return n.isFinite() && n.gt(0) && n.lte('1000000000') ? n.toFixed() : ''
}
export function alertBody(source, symbol, interval, draft) {
  const { condition, frequency } = draft
  const value = String(draft.value ?? '').trim()
  if (
    !own(alertConditions, condition) ||
    !own(alertFrequencies, frequency) ||
    !own(alertSources, source) ||
    !/^[A-Z0-9]{5,22}$/.test(symbol) ||
    !own(periodName, interval) ||
    (source === 'mark' && interval === '1s')
  )
    throw Error('请重新选择提醒市场和周期')
  if (!positive(value)) throw Error('请输入大于零的数字，最多八位小数')
  if (
    (condition === 'change_down' && new Decimal(value).gte(100)) ||
    (condition === 'day_down' && new Decimal(value).gt(100))
  )
    throw Error('下跌幅度超出范围')
  return {
    kind: 'price_alert',
    source,
    symbol,
    interval,
    condition,
    frequency,
    value: new Decimal(value).toFixed()
  }
}
export function validRule(r) {
  return (
    !!r &&
    typeof r.id === 'string' &&
    integer(r.seq) &&
    own(alertSources, r.source) &&
    /^[A-Z0-9]{5,22}$/.test(r.symbol) &&
    own(periodName, r.interval) &&
    own(alertConditions, r.condition) &&
    own(alertFrequencies, r.frequency) &&
    positive(r.value) &&
    signed(r.target) &&
    own(alertStates, r.state) &&
    validTime(r.createdMs) &&
    validTime(r.expiresMs) &&
    Number.isSafeInteger(r.fireCount) &&
    r.fireCount >= 0
  )
}
export function validAlertEvent(r) {
  return (
    !!r &&
    integer(r.seq) &&
    integer(r.cursor) &&
    typeof r.id === 'string' &&
    typeof r.read === 'boolean' &&
    own(alertSources, r.source) &&
    /^[A-Z0-9]{5,22}$/.test(r.symbol) &&
    own(periodName, r.interval) &&
    own(alertConditions, r.condition) &&
    positive(r.price) &&
    positive(r.value) &&
    signed(r.observed) &&
    signed(r.target) &&
    validTime(r.atMs)
  )
}
export function validAlertReference(r, symbol) {
  return (
    !!r &&
    r.symbol === symbol &&
    own(alertSources, r.source) &&
    own(periodName, r.interval) &&
    validTime(r.openTime) &&
    r.openTime % 1000 === 0 &&
    positive(r.price) &&
    (r.eventKind==='margin-call'
      ? r.label==='触线标记价' && ['venue-margin-mark','venue-mark'].includes(r.source) && venueSymbols.margin.some(s=>s+'USDT'===symbol) &&
        validTime(r.eventTime) && bucketStart(r.eventTime,r.interval)===r.openTime
      : r.label==='触发价')
  )
}
export function alertConditionText(r) {
  const unit = isPercentAlert(r.condition) ? '%' : ' ' + alertQuoteUnit(r.symbol)
  return alertConditions[r.condition] + ' ' + r.value + unit
}
