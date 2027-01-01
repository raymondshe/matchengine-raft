import { validProtection,protectionChartSamples,protectionRequest } from './exitProtection.js'
import Decimal from 'decimal.js'
import { bucketStart } from './chart.js'
import { validExitChartPoint } from './positionExits.js'
import { venueSymbols } from './venueMarkets.js'

const states = {
  waiting: '等待主单首笔成交',
  armed: '保护已生效',
  triggered: '保护已执行',
  cancelled: '已撤销',
  expired: '已结束'
}
export const entryState = (s) => states[s] || s
export const legName = (leg) => (leg === 'takeProfit' ? '止盈' : '止损')
const positive = (s) =>
  typeof s === 'string' &&
  /^(?:\d+(?:\.\d{1,8})?|\.\d{1,8})$/.test(s) &&
  s.length <= 32 &&
  new Decimal(s).gt(0)
const modes = ['price', 'offset', 'roi', 'pnl']

export function entryTerms({ source, mode, takeProfit, stopLoss,priceProtect }, order, reference,rule) {
  if (!['mark', 'contract'].includes(source) || !modes.includes(mode)) throw Error('请选择触发来源和输入方式')
  if (!positive(String(reference ?? ''))) throw Error('缺少开仓参考价，请刷新行情')
  if (!takeProfit && !stopLoss) throw Error('请填写止盈或止损')
  const base = new Decimal(reference),
    result = { workingType: source }
  for (const [key, value] of Object.entries({ takeProfit, stopLoss })) {
    if (!value) continue
    if (!positive(value)) throw Error(legName(key) + '数值无效')
    const up = (order.side === 'buy') === (key === 'takeProfit')
    let trigger = new Decimal(value)
    if (mode !== 'price') {
      const size = new Decimal(order.quantity)
      if (!size.gt(0)) throw Error('请先填写开仓数量')
      const distance =
        mode === 'pnl'
          ? trigger.div(size)
          : base
              .mul(trigger)
              .div(100)
              .div(mode === 'roi' ? order.leverage : 1)
      trigger = (up ? base.plus(distance) : base.minus(distance)).toDecimalPlaces(
        2,
        up ? Decimal.ROUND_CEIL : Decimal.ROUND_FLOOR
      )
    }
    if (!trigger.gt(0) || trigger.decimalPlaces() > 2 || (up ? trigger.lte(base) : trigger.gte(base)))
      throw Error(legName(key) + '价须' + (up ? '高于' : '低于') + '参考价，最小变动 0.01 USDT')
    result[key] = trigger.toFixed()
  }
  if (priceProtect) Object.assign(result,protectionRequest(rule))
  return result
}
export function validEntryProtection(p) {
  return (
    !!p &&
    typeof p.id === 'string' &&
    typeof p.owner === 'string' &&
    venueSymbols.perp.includes(p.symbol) &&
    ['long', 'short'].includes(p.side) &&
    Object.prototype.hasOwnProperty.call(states, p.state) &&
    positive(p.quantity) &&
    positive(p.reference) &&
    ['mark', 'contract'].includes(p.workingType) &&
    [p.takeProfit, p.stopLoss].some(positive) &&
    [p.takeProfit, p.stopLoss].every((v) => v === null || positive(v)) &&
    validProtection(p) && Array.isArray(p.attempts)
  )
}
export function entryAck(body, ack, owner) {
  const p = ack?.entryExit,
    t = body?.entryExit
  const same = (x, y) => (x == null ? y == null : positive(x) && positive(y) && new Decimal(x).eq(y))
  return (
    !!t &&
    validEntryProtection(p) &&
    p.owner === owner &&
    p.id === ack.id &&
    p.symbol === body.symbol &&
    p.side === (body.side === 'buy' ? 'long' : 'short') &&
    same(body.quantity, p.quantity) &&
    p.workingType === t.workingType &&
    (t.priceProtect ? p.exitProtection?.revision===t.ruleRevision : !p.exitProtection) &&
    same(t.takeProfit, p.takeProfit) &&
    same(t.stopLoss, p.stopLoss) &&
    (body.feeRevision == null || p.feeRevision === body.feeRevision)
  )
}
export function entryChartSamples(plan) {
  if (!validEntryProtection(plan)) return []
  const samples = []
  function point(key, title, source, sample, price, start) {
    if (!sample || !Number.isSafeInteger(sample.atMs)) return
    const ref = {
      source,
      symbol: plan.symbol + 'USDT',
      interval: '1m',
      field: 'cursor',
      eventKind: 'position-exit',
      eventTime: sample.atMs,
      openTime: bucketStart(sample.atMs, '1m'),
      sampleSeq: sample.fillSeq ?? null,
      price,
      label: title,
      windowStart: start <= sample.atMs ? start : null,
      windowLabel: key === 'activation' ? '下单至首笔成交' : '首笔开仓至触发'
    }
    if (validExitChartPoint(ref, ref.symbol)) samples.push({ key, title, point: ref })
  }
  for (const a of plan.attempts) {
    const source = plan.workingType === 'mark' ? 'venue-mark' : 'venue-perp'
    point(a.leg, legName(a.leg) + '触发行情', source, a, a.price, plan.activation?.atMs)
    point(a.leg + 'Level', legName(a.leg) + '设定价', source, a, plan[a.leg], plan.activation?.atMs)
  }
  point('activation', '开仓首笔成交', 'venue-perp', plan.activation, plan.activation?.price, plan.createdMs)
  return samples.concat(protectionChartSamples(plan))
}
