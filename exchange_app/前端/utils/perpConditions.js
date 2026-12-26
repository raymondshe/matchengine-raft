import Decimal from 'decimal.js'
import { orderAmount } from './orderTicket.js'
import { bucketStart } from './chart.js'
import { validExitChartPoint } from './positionExits.js'
import { priceMatchTerms } from './priceMatch.js'
import { venueSymbols } from './venueMarkets.js'

export const conditionalStates = {
  armed: '等待触发',
  queued: '等待执行',
  triggered: '已提交子单',
  rejected: '触发后被拒',
  cancelled: '已撤销',
  expired: '已到期'
}
export const directionText = (v) => (v === 'above' ? '达到或高于' : '达到或低于')
export const sourceName = (s) => (s === 'mark' ? '本站标记价' : '本站合约成交价')
const decimal = (v) => typeof v === 'string' && /^(?:\d+(?:\.\d{1,8})?|\.\d{1,8})$/.test(v) && v.length <= 32
const positive = (v) => decimal(v) && new Decimal(v).gt(0)
const time = (v) => Number.isSafeInteger(v) && v >= 1230768000000 && v < 253402300799000
const revision = (v) => typeof v === 'string' && /^(0|[1-9]\d*)$/.test(v)
const seq = (v) => typeof v === 'string' && /^[1-9]\d*$/.test(v)
const sample = (p, source) =>
  p && positive(p.price) && time(p.atMs) && (source === 'mark' ? p.fillSeq == null : seq(p.fillSeq))
export function conditionalTerms(draft, market) {
  const rule = market?.rules?.conditionalOpen
  if (
    !rule ||
    typeof draft.protect !== 'boolean' ||
    !revision(rule.ruleRevision) ||
    !Number.isInteger(rule.protectionBps) ||
    rule.protectionBps < 1 ||
    rule.protectionBps > 10000 ||
    !['above', 'below'].includes(draft.direction) ||
    !['mark', 'contract'].includes(draft.source)
  )
    throw Error('请刷新合约行情并选择条件')
  const trigger = orderAmount(draft.price, '0.01', '触发价')
  const reference =
    draft.source === 'mark' && market.mark?.fresh
      ? market.mark.price
      : draft.source === 'contract'
        ? market.fills?.[0]?.price
        : null
  if (!positive(reference)) throw Error('所选来源暂无可用行情')
  if (draft.direction === 'above' ? trigger.lte(reference) : trigger.gte(reference))
    throw Error('触发价已达到，请重新核对方向')
  return {
    direction: draft.direction,
    workingType: draft.source,
    triggerPrice: trigger.toFixed(),
    priceProtect: draft.protect,
    ...(draft.protect ? { ruleRevision: rule.ruleRevision } : {})
  }
}
export function validConditional(p) {
  if (
    !p ||
    typeof p.id !== 'string' ||
    !p.owner ||
    !venueSymbols.perp.includes(p.symbol) ||
    !['buy', 'sell'].includes(p.side) ||
    !['above', 'below'].includes(p.direction) ||
    !['mark', 'contract'].includes(p.workingType) ||
    !positive(p.quantity) ||
    !positive(p.triggerPrice) ||
    !sample(p.reference, p.workingType) ||
    !Object.prototype.hasOwnProperty.call(conditionalStates, p.state)
  )
    return false
  if (!(
    (p.type === 'market' && p.price === null && p.priceMatch === null) ||
    (p.type === 'limit' &&
      (p.priceMatch ? !!priceMatchTerms(p.priceMatch) && p.price === null : positive(p.price)))
  ))
    return false
  if (
    !time(p.createdMs) ||
    !time(p.updatedMs) ||
    !revision(p.feeRevision) ||
    ![1, 2, 3, 5, 10].includes(p.leverage) ||
    !['GTC', 'IOC', 'FOK', 'GTX', 'GTD'].includes(p.timeInForce) ||
    (p.type === 'market' && p.timeInForce !== 'IOC') ||
    (p.timeInForce === 'GTD' ? !time(p.goodTillDate) : p.goodTillDate !== null) ||
    !/^[0-9a-f]{64}$/.test(p.termsDigest)
  )
    return false
  const trigger = new Decimal(p.triggerPrice),
    ref = new Decimal(p.reference.price),
    above = p.direction === 'above'
  if (above ? ref.gte(trigger) : ref.lte(trigger)) return false
  if (p.protectionBps != null) {
    if (
      !Number.isSafeInteger(p.protectionBps) ||
      p.protectionBps < 1 ||
      p.protectionBps > 10000 ||
      !revision(p.ruleRevision)
    )
      return false
  } else if (p.ruleRevision !== null) return false
  const o = p.observation
  if (o) {
    if (
      !['mark', 'contract'].includes(o.source) ||
      !sample(o[p.workingType], p.workingType) ||
      !sample(o[o.source], o.source) ||
      (o.mark != null && !sample(o.mark, 'mark')) ||
      (o.contract != null && !sample(o.contract, 'contract'))
    )
      return false
    const observed = new Decimal(o[p.workingType].price)
    if (above ? observed.lt(trigger) : observed.gt(trigger)) return false
    if (p.protectionBps == null && o.source !== p.workingType) return false
    if (p.protectionBps != null) {
      if (!o.mark || !o.contract) return false
      const last = new Decimal(o.contract.price)
      if (new Decimal(o.mark.price).minus(last).abs().times(10000).gt(last.times(p.protectionBps)))
        return false
    }
  } else if (['queued', 'triggered', 'rejected'].includes(p.state)) return false
  if (p.state === 'armed' && o) return false
  const c = p.child
  return p.state === 'triggered'
    ? typeof c?.id === 'string' &&
        c.id.length > 0 &&
        positive(c.price) &&
        positive(c.quantity) &&
        ['open', 'expired', 'cancelled', 'filled', 'expired_in_match'].includes(c.state) &&
        [c.filled, c.prevented, c.remaining].every(decimal) &&
        new Decimal(c.filled).plus(c.remaining).plus(c.prevented).eq(c.quantity)
    : c === null
}
export function matchesConditional(body, ack, owner) {
  const p = ack?.conditional
  const eq = (l, r) => (l == null ? r == null : positive(l) && positive(r) && new Decimal(l).eq(r))
  return (
    validConditional(p) &&
    ack.id === p.id &&
    p.owner === owner &&
    p.symbol === body.symbol &&
    p.side === body.side &&
    p.direction === body.direction &&
    eq(body.triggerPrice, p.triggerPrice) &&
    p.workingType === body.workingType &&
    p.type === body.type &&
    eq(body.quantity, p.quantity) &&
    eq(body.price, p.price) &&
    (body.priceMatch ?? null) === p.priceMatch &&
    p.leverage === body.leverage &&
    p.timeInForce === (body.timeInForce ?? (body.type === 'market' ? 'IOC' : 'GTC')) &&
    (body.goodTillDate ?? null) === p.goodTillDate &&
    (!body.selfTradePreventionMode || body.selfTradePreventionMode === p.selfTradePreventionMode) &&
    (!body.feeRevision || body.feeRevision === p.feeRevision) &&
    (body.priceProtect === true) === (p.protectionBps != null) &&
    (!body.priceProtect || p.ruleRevision === body.ruleRevision)
  )
}
export function conditionalSamples(p) {
  if (!validConditional(p)) return []
  const result = []
  function add(key, title, source, s, price) {
    if (!s) return
    const point = {
      eventKind: 'position-exit',
      field: 'cursor',
      symbol: p.symbol + 'USDT',
      source: source === 'mark' ? 'venue-mark' : 'venue-perp',
      interval: '1m',
      label: title,
      price,
      eventTime: s.atMs,
      openTime: bucketStart(s.atMs, '1m'),
      sampleSeq: s.fillSeq ?? null,
      windowStart: p.createdMs <= s.atMs ? p.createdMs : null,
      windowLabel: '设单至触发'
    }
    if (validExitChartPoint(point, point.symbol)) result.push({ key, title, point })
  }
  const o = p.observation,
    signal = o?.[p.workingType]
  if (signal) {
    add('observed', '实际触发行情', p.workingType, signal, signal.price)
    add('threshold', '设定触发价', p.workingType, signal, p.triggerPrice)
  }
  if (o && p.protectionBps != null) {
    const peer = p.workingType === 'mark' ? 'contract' : 'mark'
    add('companion', '价差核对行情', peer, o[peer], o[peer]?.price)
  }
  add('reference', '设单参考价', p.workingType, p.reference, p.reference.price)
  return result
}
