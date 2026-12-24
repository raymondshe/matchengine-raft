import {defaultPrevention,checkPrevention} from './selfTrade.js'
import { validProtection, protectionChartSamples, protectionRequest } from './exitProtection.js'
import Decimal from 'decimal.js'
import { attachTargets, validTargetHistory } from './exitTargets.js'
import { bucketStart } from './chart.js'
import { venueSymbols } from './venueMarkets.js'
import { priceMatchTerms, priceMatchLabel, validPricing } from './priceMatch.js'

export const exitLegs = [
  ['takeProfit', '止盈'],
  ['stopLoss', '止损']
]
export const exitPolicies = {GTC: '持续有效', IOC: '立即成交并撤余', FOK: '全部成交或撤销'}
export const exitStates = {
  armed: '待触发',
  triggered: '已触发',
  expired: '已失效',
  replaced: '已被替换',
  cancelled: '已撤销'
}
export const exitSource = (type) => (type === 'contract' ? '本站合约成交价' : '本站标记价')
export const aboveReference = (side, key) => (side === 'long') === (key === 'takeProfit')
const decimalText = (v) =>
  typeof v === 'string' && v.length <= 32 && /^(?:\d+(?:\.\d{1,8})?|\.\d{1,8})$/.test(v)
const positive = (v) => decimalText(v) && new Decimal(v).gt(0) && new Decimal(v).lte('1000000000')
export function closeFraction(available, percent) {
  if (!positive(available) || ![25,50,75,100].includes(percent)) return ''
  const size = new Decimal(available).times(percent).div(100).toDecimalPlaces(4,Decimal.ROUND_FLOOR)
  return size.isPositive() && !size.isZero() ? size.toFixed() : ''
}
const validLeg = (leg) =>
  leg === null ||
  (positive(leg?.trigger) &&
    (leg.execution === 'market' ? leg.price === null && !leg.priceMatch : leg.execution === 'limit' &&
      (leg.priceMatch ? !!priceMatchTerms(leg.priceMatch) && leg.price === null : positive(leg.price)) &&
      (!leg.timeInForce || Object.prototype.hasOwnProperty.call(exitPolicies,leg.timeInForce))))
export function exitExecutionLabel(leg) {
  if (leg.execution !== 'limit') return '保护市价'
  const price = leg.priceMatch ? '触发时取'+priceMatchLabel(leg.priceMatch) : '限价 '+leg.price
  return price+' · '+(leg.timeInForce || 'GTC')
}
const validCallback = (v) => decimalText(v) && new Decimal(v).gte('0.1') && new Decimal(v).lte(20) && new Decimal(v).decimalPlaces() <= 2
const sampleSeq = (v, source) => source === 'mark' ? v === null : typeof v === 'string' && /^[1-9]\d*$/.test(v)
function validTrailing(p) {
  const t = p.trailing
  if (!t || p.takeProfit !== null || p.stopLoss !== null || !validCallback(t.callbackRate) ||
      !positive(t.referencePrice) || !Number.isSafeInteger(t.referenceMs) ||
      !sampleSeq(t.referenceSeq, p.workingType) || (t.activationPrice !== null && !positive(t.activationPrice))) return false
  if (t.activatedMs === null)
    return t.activationPrice !== null && t.activatedPrice === null && t.activatedSeq === null && t.extreme === null && t.stopPrice === null
  return Number.isSafeInteger(t.activatedMs) && positive(t.activatedPrice) && sampleSeq(t.activatedSeq,p.workingType) &&
    positive(t.extreme) && decimalText(t.stopPrice)
}
export function exitStateText(p) {
  if (p.strategy === 'trailing' && p.state === 'armed') return p.trailing?.activatedMs == null ? '待激活' : '跟踪中'
  return exitStates[p.state]
}
export function trailingLevels(p) {
  if (p?.strategy !== 'trailing' || p.state !== 'armed' || !p.trailing) return []
  const t = p.trailing, source = p.workingType === 'mark' ? '·标记' : '·成交'
  if (t.activatedMs == null) return [{kind:'trailingStop',label:'跟踪激活'+source,price:t.activationPrice}]
  return [
    {kind:'trailingExtreme',label:(p.side === 'long' ? '跟踪高点' : '跟踪低点')+source,price:t.extreme},
    {kind:'trailingStop',label:'跟踪止损'+source,price:t.stopPrice}
  ]
}
const coverageId = (v) => typeof v === 'string' && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i.test(v)
export function validExitCoverage(plan) {
  const c=plan?.coverage
  if (c == null) return true
  if (!coverageId(c.root) || !coverageId(plan.id) || !positive(c.granted) || !decimalText(c.delegated) ||
      !decimalText(c.cap) || !new Decimal(c.cap).plus(c.delegated).eq(c.granted) ||
      (plan.quantity != null && (!positive(plan.quantity) || !new Decimal(c.granted).eq(plan.quantity)))) return false
  if (c.parent===null) return c.root===plan.id && c.sourceSize===null && c.moved===null && c.inheritedExtreme===null
  return coverageId(c.parent) && c.parent!==plan.id && c.root!==plan.id && positive(c.sourceSize) &&
    positive(c.moved) && new Decimal(c.moved).lte(c.sourceSize) && new Decimal(c.granted).lte(c.moved) &&
    (c.inheritedExtreme===null || (plan.strategy==='trailing' && positive(c.inheritedExtreme)))
}
export function validExitPlan(p) {
  return (
    p &&
    typeof p.id === 'string' &&
    typeof p.contract === 'string' &&
    typeof p.symbol === 'string' &&
    ['mark', 'contract'].includes(p.workingType) &&
    ['long', 'short'].includes(p.side) &&
    Object.prototype.hasOwnProperty.call(exitStates, p.state) &&
    (p.strategy === 'trailing' ? validTrailing(p) :
      (p.strategy == null || p.strategy === 'fixed') && !p.trailing && !!(p.takeProfit || p.stopLoss) &&
      validLeg(p.takeProfit) && validLeg(p.stopLoss)) && validProtection(p) && validTargetHistory(p) &&
    (p.quantity === null || positive(p.quantity)) && validExitCoverage(p) &&
    (p.observedPrice === null || positive(p.observedPrice)) &&
    (p.order === null ||
      (typeof p.order?.id === 'string' &&
        positive(p.order.quantity) &&
        positive(p.order.price) &&
        (!p.order.initialPricing || validPricing(p.order.initialPricing,p.symbol,p.side==='long'?'sell':'buy',p[p.leg]?.priceMatch)) &&
        decimalText(p.order.filled) &&
        decimalText(p.order.remaining)))
  )
}
const chartTime = t => Number.isSafeInteger(t) && t >= 1230768000000 && t < 253402300799000

export function validExitChartPoint(p, symbol) {
  return !!p && p.eventKind === 'position-exit' && p.symbol === symbol &&
    venueSymbols.perp.some(base => base + 'USDT' === symbol) && p.field === 'cursor' &&
    ['venue-mark','venue-perp'].includes(p.source) && p.interval === '1m' && chartTime(p.eventTime) &&
    p.openTime === bucketStart(p.eventTime,'1m') && positive(p.price) &&
    sampleSeq(p.sampleSeq, p.source === 'venue-mark' ? 'mark' : 'contract')
}

export function exitChartSamples(plan) {
  if (!validExitPlan(plan)) return []
  const samples = []
  function add(key, title, price, time, seq, start) {
    if (!chartTime(time)) return
    const point = {
      source: plan.workingType === 'mark' ? 'venue-mark' : 'venue-perp',
      symbol: plan.symbol + 'USDT', interval:'1m', field:'cursor', eventKind:'position-exit',
      eventTime:time, openTime:bucketStart(time,'1m'), sampleSeq:seq, price, label:title,
      windowStart:chartTime(start) && start<=time ? start : null,
      windowLabel:plan.coverage?.parent ? '接续至触发' : '设单至触发'
    }
    if (validExitChartPoint(point, point.symbol)) samples.push({key, title, point})
  }
  if (['triggered','expired'].includes(plan.state) && ['takeProfit','stopLoss','trailingStop'].includes(plan.leg)) {
    add('observed','实际触发价',plan.observedPrice,plan.observedMs,plan.observedSeq,plan.createdMs)
    const threshold = plan.leg === 'trailingStop' ? plan.trailing?.stopPrice : plan[plan.leg]?.trigger
    if (samples.length) add('threshold','触发线',threshold,plan.observedMs,plan.observedSeq,plan.createdMs)
  }
  if (plan.strategy === 'trailing') {
    const t = plan.trailing
    add('activation','实际激活价',t.activatedPrice,t.activatedMs,t.activatedSeq)
    add('reference','设单参考价',t.referencePrice,t.referenceMs,t.referenceSeq)
  }
  return samples.concat(protectionChartSamples(plan))
}
export function exitDraft(lot, active, source, strategy = 'fixed') {
  const latest = active?.contract === lot.id && (active.strategy || 'fixed') === strategy ? active : null
  const plan = latest?.state === 'armed' ? latest : null
  const fields = Object.fromEntries(
    exitLegs.map(([key]) => [
      key,
      {
        ...(plan?.triggerEstimates?.[key] ? {priorTarget:plan.triggerEstimates[key]} : {}),
        trigger: plan?.[key]?.trigger || '',
        execution: plan?.[key]?.execution || 'market',
        price: plan?.[key]?.price || '',
        priceMatch: plan?.[key]?.priceMatch || '',
        timeInForce: plan?.[key]?.execution === 'limit' ? plan[key].timeInForce || 'GTC' : 'GTC'
      }
    ])
  )
  return {
    contract: lot.id,
    replace: plan?.id || null,
    strategy,
    expectedLatest: latest?.id || null,
    workingType: plan?.workingType || source,
    priceProtect: !!plan?.exitProtection,
    followPosition: plan ? !!plan.coverage : true,
    expectedDelegated: plan?.coverage?.delegated ?? null,
    selfTradePreventionMode:plan?.selfTradePreventionMode || defaultPrevention,
    sizeMode: plan?.quantity ? 'fixed' : 'all',
    quantity: plan?.quantity && plan.coverage ? Decimal.min(plan.coverage.cap,lot.quantity).toFixed() : plan?.quantity || '',
    ...(strategy === 'trailing'
      ? { callbackRate: plan?.trailing?.callbackRate || '', activationPrice: plan?.trailing?.activationPrice || '' }
      : fields)
  }
}
function entered(value, step, label) {
  const s = String(value ?? '').trim()
  if (!positive(s) || !new Decimal(s).mod(step).isZero())
    throw Error(label + '须为 ' + step + ' 的正整数倍')
  return new Decimal(s).toFixed()
}
export function exitCommand(d, info, symbol) {
  const lot = info?.selected,
    prior = d.strategy === 'trailing' ? info?.trailingPlan : info?.exitPlan
  if (
    !lot ||
    info.exitContract !== lot.id ||
    d.contract !== lot.id ||
    (prior?.state === 'armed' ? prior.id : null) !== d.replace ||
    (prior?.id || null) !== d.expectedLatest
  )
    throw Error('持仓或原条件已变化，请重新打开设置')
  if (
    info.frozen ||
    !info.mark?.fresh ||
    !lot.valuation ||
    lot.valuation.ownTriggered ||
    lot.valuation.pairedTriggered
  )
    throw Error('当前仓位暂不可设置条件单')
  if (!['mark', 'contract'].includes(d.workingType) || !['all', 'fixed'].includes(d.sizeMode))
    throw Error('请选择触发依据和数量方式')
  const ref = (d.workingType === 'mark' ? info.mark : info.lastTrade)?.price
  if (!positive(ref)) throw Error('等待所选行情来源的价格')
  const body = {
    kind: 'position_exit',
    symbol,
    contract: lot.id,
    replace: d.replace,
    expectedLatest: d.expectedLatest,
    workingType: d.workingType,
    sizeMode: d.sizeMode
  }
  if (d.priceProtect) {
    if (d.strategy === 'trailing') throw Error('价差保护适用于固定止盈止损')
    Object.assign(body, protectionRequest(info.exitPriceProtection), {strategy:'protectedFixed'})
  }
  if (d.replace && prior?.exitProtection) body.previousProtectionRevision=prior.exitProtection.revision
  if (d.replace && prior?.coverage && prior.coverage.delegated !== d.expectedDelegated)
    throw Error('原仓保护数量已变化，请重新打开设置')
  if (info.exitCoverage === true && d.followPosition) body.followPosition=true
  if (prior?.coverage && d.replace) body.expectedDelegated=d.expectedDelegated
  if(d.selfTradePreventionMode)body.selfTradePreventionMode=checkPrevention('perp',d.selfTradePreventionMode)
  if (d.sizeMode === 'fixed') {
    body.quantity = entered(d.quantity, '0.0001', '数量')
    if (new Decimal(body.quantity).gt(lot.quantity)) throw Error('固定数量超过当前仓位')
  }
  if (d.strategy === 'trailing') {
    const rate = String(d.callbackRate ?? '').trim()
    if (!validCallback(rate)) throw Error('回调率范围为 0.1% 至 20%，最多两位小数')
    const activation = String(d.activationPrice ?? '').trim()
    body.strategy = 'trailing'
    body.callbackRate = new Decimal(rate).toFixed()
    body.activationPrice = activation ? entered(activation, '0.01', '激活价') : null
    if (body.activationPrice && (lot.side === 'long' ? new Decimal(activation).lte(ref) : new Decimal(activation).gte(ref)))
      throw Error('激活价须' + (lot.side === 'long' ? '高于' : '低于') + '当前' + exitSource(d.workingType))
    return body
  }
  for (const [key, label] of exitLegs) {
    const l = d[key]
    if (l.priorTarget) throw Error('请为' + label + '重新试算，或明确选择沿用价格')
    if (!String(l.trigger).trim()) {
      if (l.execution === 'limit' && (String(l.price).trim() || l.priceMatch)) throw Error('请输入' + label + '触发价')
      body[key] = null
      continue
    }
    const trigger = entered(l.trigger, '0.01', label + '触发价'),
      above = aboveReference(lot.side, key)
    if (above ? new Decimal(trigger).lte(ref) : new Decimal(trigger).gte(ref))
      throw Error(label + '触发价须' + (above ? '高于' : '低于') + '当前' + exitSource(d.workingType))
    if (!['market', 'limit'].includes(l.execution)) throw Error('请选择执行方式')
    body[key] = { trigger, execution: l.execution }
    if (l.execution === 'limit') {
      const policy = l.timeInForce ?? 'GTC'
      if (!Object.prototype.hasOwnProperty.call(exitPolicies,policy)) throw Error('请选择限价单有效方式')
      if (l.priceMatch) {
        if (!priceMatchTerms(l.priceMatch)) throw Error('请选择有效的盘口档位')
        body[key].priceMatch=l.priceMatch
      } else body[key].price = entered(l.price, '0.01', label + '委托价')
      if (policy !== 'GTC') body[key].timeInForce = policy
    }
  }
  if (!body.takeProfit && !body.stopLoss) throw Error('请至少填写一个触发价')
  return attachTargets(body,d,info)
}
