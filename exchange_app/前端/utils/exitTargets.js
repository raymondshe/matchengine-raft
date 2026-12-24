import Decimal from 'decimal.js'
import { calcInput, validScenario } from './perpCalculator.js'
import { validFeeRates } from './tradeFees.js'

const D = Decimal.clone({ precision: 65 })
const legs = ['takeProfit', 'stopLoss']
const number = (s) =>
  typeof s === 'string' && /^-?(?:0|[1-9]\d{0,32})(?:\.\d{0,7}[1-9])?$/.test(s) && s !== '-0'
const positive = (s) => number(s) && new D(s).gt(0)
const trunc = (x) => x.toDecimalPlaces(8, D.ROUND_DOWN)
const exact = (a, b) =>
  a && b && Object.keys(a).length === Object.keys(b).length && Object.keys(a).every((k) => a[k] === b[k])
const stale = '仓位、费率或输入已变化，请重新试算'
export function targetRequest(d, info, symbol, leg, mode, input, negative) {
  const lot = info?.selected
  if (
    !lot ||
    lot.id !== d.contract ||
    info.exitContract !== d.contract ||
    info.frozen ||
    !info.mark?.fresh ||
    !lot.valuation ||
    lot.valuation.ownTriggered ||
    lot.valuation.pairedTriggered ||
    !validFeeRates(info.feeSchedule) ||
    !positive(lot.closeable)
  )
    throw Error('暂无可平数量或持仓待更新')
  if (
    !legs.includes(leg) ||
    !['net', 'roi'].includes(mode) ||
    !['fixed', 'all'].includes(d.sizeMode) ||
    !['mark', 'contract'].includes(d.workingType)
  )
    throw Error('请核对触发条件')
  const value = calcInput(input)
  if (!value) throw Error('请填写目标数值，最多 8 位小数')
  const spec = {
    symbol,
    contract: lot.id,
    exitRole: 'taker',
    sizeMode: d.sizeMode === 'all' ? 'available' : 'quantity',
    triggerLeg: leg,
    triggerSource: d.workingType,
    targetMode: mode,
    target: negative && value !== '0' ? '-' + value : value
  }
  if (d.sizeMode === 'fixed') {
    spec.size = calcInput(d.quantity, 4)
    if (!spec.size || spec.size === '0' || new D(spec.size).gt(lot.closeable))
      throw Error('请先填写固定数量，不能超过当前可平量')
  }
  return spec
}

function validTerms(t, leg, plan) {
  if (
    !t ||
    !plan ||
    t.leg !== leg ||
    !legs.includes(leg) ||
    !['roi', 'net'].includes(t.mode) ||
    !Number.isSafeInteger(t.atMs) ||
    t.atMs <= 0 ||
    t.expiresMs !== t.atMs + 120000 ||
    !Number.isSafeInteger(t.takerPpm) ||
    t.takerPpm < 0 ||
    t.takerPpm > 1e6 ||
    typeof t.feeRevision !== 'string' ||
    !/^(0|[1-9]\d{0,18})$/.test(t.feeRevision) ||
    (t.feeRevision === '0' && t.takerPpm !== 0) ||
    t.workingType !== plan.workingType ||
    !['long', 'short'].includes(plan.side) ||
    !['mark', 'contract'].includes(t.workingType) ||
    plan[leg]?.execution !== 'market' ||
    plan[leg].trigger !== t.trigger ||
    ![t.positionQuantity, t.entry, t.closeable, t.quantity, t.trigger].every(positive) ||
    ![t.positionMargin, t.initialMargin, t.gross, t.target, t.targetNet, t.exitFee, t.net].every(number)
  )
    return false
  const q = new D(t.quantity),
    margin = new D(t.initialMargin),
    exit = new D(t.trigger)
  if (
    q.gt(t.closeable) ||
    new D(t.closeable).gt(t.positionQuantity) ||
    !q.mod('0.0001').eq(0) ||
    !exit.mod('0.01').eq(0) ||
    margin.lt(0) ||
    !margin.eq(trunc(new D(t.positionMargin).times(q).div(t.positionQuantity))) ||
    (plan.quantity == null
      ? t.sizeMode !== 'all' || t.quantity !== t.closeable
      : t.sizeMode !== 'fixed' || t.quantity !== plan.quantity)
  )
    return false
  const gross = trunc(exit.minus(t.entry).times(q)).mul(plan.side === 'long' ? 1 : -1)
  const fee = trunc(trunc(exit.times(q)).mul(t.takerPpm).div(1e6))
  const net = gross.minus(fee)
  const goal =
    t.mode === 'net'
      ? t.target
      : new D(t.target).mul(margin).div(100).toDecimalPlaces(8, D.ROUND_CEIL).toFixed()
  return (
    (t.mode !== 'roi' || margin.gt(0)) &&
    t.targetNet === goal &&
    gross.eq(t.gross) &&
    fee.eq(t.exitFee) &&
    net.eq(t.net) &&
    net.gte(goal) &&
    t.roi === (margin.eq(0) ? null : trunc(net.mul(100).div(margin)).toFixed())
  )
}
export function validTargetHistory(plan) {
  const m = plan?.triggerEstimates
  if (m === undefined) return true
  try {
    return (
      !!m &&
      plan.strategy === 'fixed' &&
      Object.keys(m).length > 0 &&
      Object.entries(m).every(([k, t]) => validTerms(t, k, plan))
    )
  } catch {
    return false
  }
}
export function targetIssue(e, d, info, leg) {
  const t = e?.terms,
    lot = info?.selected,
    rates = info?.feeSchedule
  if (
    !t ||
    !lot ||
    lot.id !== d.contract ||
    typeof e.stamp !== 'string' ||
    !/^[a-f0-9]{64}$/.test(e.stamp) ||
    !validFeeRates(rates) ||
    t.feeRevision !== rates.revision ||
    t.takerPpm !== rates.takerPpm ||
    t.sizeMode !== d.sizeMode ||
    t.positionQuantity !== lot.quantity ||
    t.positionMargin !== lot.margin ||
    t.closeable !== lot.closeable ||
    t.entry !== lot.entry ||
    !validTerms(t, leg, {
      side: lot.side,
      workingType: d.workingType,
      quantity: d.sizeMode === 'fixed' ? calcInput(d.quantity, 4) : null,
      [leg]: { execution: 'market', trigger: t.trigger }
    })
  )
    return stale
  if (info.serverTime >= t.expiresMs) return '试算已过期，请重新试算'
  const price = (d.workingType === 'mark' ? info.mark : info.lastTrade)?.price
  if (
    !positive(price) ||
    ((lot.side === 'long') === (leg === 'takeProfit')
      ? new D(price).gte(t.trigger)
      : new D(price).lte(t.trigger))
  )
    return '行情已越过触发价，请调整目标'
  return ''
}
export function checkedTarget(r, s, owner, d, info) {
  const e = r?.triggerEstimate,
    t = e?.terms
  if (
    !validScenario(r, s, owner) ||
    !t ||
    r.positionSide !== info.selected?.side ||
    !r.mark?.fresh ||
    r.ownAtExit ||
    r.pairedAtExit ||
    t.target !== s.target ||
    t.mode !== s.targetMode ||
    t.atMs !== r.serverMs ||
    t.trigger !== r.exit ||
    t.feeRevision !== r.feeSchedule.revision ||
    t.takerPpm !== r.feeSchedule.takerPpm ||
    ![
      'net',
      'targetNet',
      'roi',
      'gross',
      'quantity',
      'exitFee',
      'entry',
      'initialMargin',
      'closeable',
      'positionQuantity',
      'positionMargin'
    ].every((k) => t[k] === r[k])
  )
    throw Error('试算结果与本次请求不符')
  const issue = targetIssue(e, d, info, s.triggerLeg)
  if (issue) throw Error(issue)
  return e
}
export function attachTargets(body, d, info) {
  const pairs = {}
  for (const key of legs) {
    const e = d[key]?.estimate
    if (!e) continue
    const issue = targetIssue(e, d, info, key)
    if (issue) throw Error(issue)
    if (body[key]?.execution !== 'market' || body[key].trigger !== e.terms.trigger) throw Error(stale)
    pairs[key] = e
  }
  if (Object.keys(pairs).length) {
    body.strategy = 'targetFixed'
    body.triggerEstimates = pairs
  }
  return body
}
export function targetReceipt(item, body) {
  const m = body.triggerEstimates,
    actual = item.triggerEstimates
  if (!m) return !actual
  return (
    !!actual &&
    Object.keys(m).length === Object.keys(actual).length &&
    Object.entries(m).every(([k, e]) => exact(e.terms, actual[k]))
  )
}
export const targetText = (t) =>
  t.mode === 'roi' ? '目标收益率 ' + t.target + '%' : '目标净盈亏 ' + t.target + ' USDT'
