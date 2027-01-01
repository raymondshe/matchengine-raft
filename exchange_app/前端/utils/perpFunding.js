import Decimal from 'decimal.js'

export const fundingQuality = {
  waiting: '等待首次采样',
  sampled: '盘口采样正常',
  mark: '等待有效标记价',
  depth: '双边盘口深度不足',
  crossed: '买卖盘口交叉',
  stale: '采样已过期',
  settling: '结算中'
}
export const fundingStates = {
  settled: '已结算',
  coverage: '有效采样不足，本期免收付',
  closing_depth: '临近结算缺少有效双边盘口，本期免收付',
  mark: '结算时缺少有效标记价，本期免收付',
  offline: '服务离线期间免收付'
}
const decimal = (value) => typeof value === 'string' && /^-?(?:0|[1-9]\d*)(?:\.\d{1,8})?$/.test(value)
const quantity = (value) => decimal(value) && !value.startsWith('-')
const time = (value) => Number.isSafeInteger(value) && value > 0
export function validFundingQuote(q, symbol) {
  return (
    q?.symbol === symbol &&
    time(q.serverMs) &&
    time(q.endsMs) &&
    Object.prototype.hasOwnProperty.call(fundingQuality, q.quality) &&
    Number.isSafeInteger(q.samples) &&
    q.samples >= 0 &&
    Number.isSafeInteger(q.required) &&
    q.required > 0 &&
    q.required <= q.slots &&
    q.samples <= q.slots &&
    quantity(q.impact) &&
    [q.index, q.ask, q.bid].every((n) => n === null || quantity(n)) &&
    (q.ratePercent === null || (q.quality === 'sampled' && decimal(q.ratePercent)))
  )
}
export function validFundingPayment(p, symbol) {
  if (
    !p ||
    (symbol && p.symbol !== symbol) ||
    !time(p.endsMs) ||
    !p.ref ||
    !p.contract ||
    !['long', 'short'].includes(p.side) ||
    !['pay', 'receive', 'flat'].includes(p.direction) ||
    ![p.expected, p.paid, p.shortfall, p.quantity, p.mark].every(quantity) ||
    !decimal(p.income) ||
    !decimal(p.ratePercent)
  )
    return false
  const paid = new Decimal(p.paid)
  if (!paid.plus(p.shortfall).eq(p.expected) || !paid.times(p.direction === 'pay' ? -1 : 1).eq(p.income))
    return false
  const rate = new Decimal(p.ratePercent)
  if (
    p.direction === 'flat'
      ? !rate.isZero() || !paid.isZero()
      : rate.isZero() || (rate.gt(0) === (p.side === 'long')) !== (p.direction === 'pay')
  )
    return false
  if (p.fromFree != null || p.fromMargin != null)
    return (
      quantity(p.fromFree) && quantity(p.fromMargin) && new Decimal(p.fromFree).plus(p.fromMargin).eq(paid)
    )
  return p.direction !== 'pay'
}
export function fundingCountdown(endsMs, serverMs) {
  if (!time(endsMs) || !time(serverMs)) return '—'
  const seconds = Math.max(0, Math.ceil((endsMs - serverMs) / 1000))
  const pad = (v) => String(v).padStart(2, '0')
  return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60].map(pad).join(':')
}
export function signedFunding(value) {
  return decimal(value) && new Decimal(value).gt(0) ? '+' + value : value
}
