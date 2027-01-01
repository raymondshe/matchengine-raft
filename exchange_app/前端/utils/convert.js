import Decimal from 'decimal.js'
const Exact = Decimal.clone({ precision: 56 })
export const convertCoins = ['USDT', 'BTC', 'ETH', 'BNB', 'SOL']
export const convertWallets = { funding: '资金账户', spot: '现货账户' }
export const convertModes = { instant: '即时', limit: '限价', recurring: '定期' }
export const convertCadences = { day: '每天', week: '每周', month: '每月' }
export const convertStates = {
  active: '执行中',
  filled: '已成交',
  cancelled: '已取消',
  expired: '已到期',
  paused: '已暂停',
  restricted: '因账户保护结束'
}
export const convertActions = {
  created: '计划已创建',
  filled: '兑换成交',
  skipped: '本期跳过',
  paused: '本期暂停',
  resumed: '计划已恢复',
  cancelled: '已取消',
  expired: '已到期',
  restricted: '账户保护已结束计划'
}
export const convertReasons = {
  asset_hold: '资产正在核对区块',
  stale_price: '参考行情尚未更新',
  precision: '金额超出兑换精度',
  limit_price: '尚未达到最低到账数量',
  balance: '支付账户余额不足',
  balance_limit: '到账账户余额已达上限',
  inventory: '当时可用库存不足'
}
const uuid = (v) => typeof v === 'string' && /^[a-f\d]{8}(-[a-f\d]{4}){3}-[a-f\d]{12}$/i.test(v)
export const quantityText = (v) =>
  typeof v === 'string' &&
  v.length <= 22 &&
  /^(?:\d+(?:\.\d{1,8})?|\.\d{1,8})$/.test(v) &&
  new Exact(v).gt(0) &&
  new Exact(v).lte('1000000000')
export const validPair = (p) =>
  !!p &&
  convertCoins.includes(p.from) &&
  convertCoins.includes(p.to) &&
  p.from !== p.to &&
  ['funding', 'spot'].includes(p.payWallet) &&
  ['funding', 'spot'].includes(p.receiveWallet)
export const samePair = (a, b) =>
  validPair(a) && validPair(b) && ['from', 'to', 'payWallet', 'receiveWallet'].every((k) => a[k] === b[k])
export const exchangeRate = (pay, receive) =>
  quantityText(pay) && quantityText(receive)
    ? new Exact(receive).div(pay).toSignificantDigits(12).toFixed()
    : '—'
export function limitMinimum(amount, rate) {
  if (!quantityText(amount) || !quantityText(rate)) return ''
  const total = new Exact(amount).mul(rate).toDecimalPlaces(8, Decimal.ROUND_CEIL).toFixed()
  return quantityText(total) ? total : ''
}
function amountsMatch(q) {
  const num = new Exact(q.fromPrice).mul(10000 - q.spreadBps)
  const den = new Exact(q.toPrice).mul(10000)
  if (q.pair.from === 'USDT' && !new Exact(q.fromPrice).eq(1)) return false
  if (q.pair.to === 'USDT' && !new Exact(q.toPrice).eq(1)) return false
  return q.unit === 'from'
    ? new Exact(q.pay).mul(num).div(den).toDecimalPlaces(8, Exact.ROUND_FLOOR).eq(q.receive)
    : new Exact(q.receive).mul(den).div(num).toDecimalPlaces(8, Exact.ROUND_CEIL).eq(q.pay)
}
export function acceptedQuote(q, owner, form) {
  return (
    typeof owner === 'string' &&
    owner.length > 0 &&
    q?.owner === owner &&
    uuid(q.id) &&
    samePair(q.pair, form?.pair) &&
    ['from', 'to'].includes(q.unit) &&
    q.unit === form.unit &&
    quantityText(form.amount) &&
    quantityText(q.requested) &&
    new Exact(form.amount).eq(q.requested) &&
    quantityText(q.pay) &&
    quantityText(q.receive) &&
    new Exact(q.unit === 'from' ? q.pay : q.receive).eq(q.requested) &&
    quantityText(q.fromPrice) &&
    quantityText(q.toPrice) &&
    Number.isInteger(q.spreadBps) &&
    q.spreadBps >= 0 &&
    q.spreadBps < 10000 &&
    Number.isSafeInteger(q.issuedMs) &&
    Number.isSafeInteger(q.expiresMs) &&
    q.expiresMs - q.issuedMs === 10000 &&
    [q.fromMarkMs, q.toMarkMs].every(
      (ms) => Number.isSafeInteger(ms) && q.issuedMs >= ms && q.issuedMs - ms <= 90000
    ) &&
    amountsMatch(q) &&
    typeof q.proof === 'string' &&
    /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]{43}$/.test(q.proof) &&
    q.proof.length <= 4500
  )
}
export function quoteTimeLeft(q, start, elapsed) {
  return q && Number.isFinite(start) && Number.isFinite(elapsed) && elapsed >= start
    ? Math.max(0, q.expiresMs - q.issuedMs - (elapsed - start))
    : 0
}
export const validPlan = (p, owner) =>
  p?.owner === owner &&
  uuid(p.id) &&
  ['limit', 'recurring'].includes(p.mode) &&
  Object.prototype.hasOwnProperty.call(convertStates, p.state) &&
  validPair(p.pair) &&
  quantityText(p.quantity) &&
  /^[1-9]\d*$/.test(p.revision) &&
  Number.isSafeInteger(p.dueMs)
export const validFill = (f, owner) =>
  f?.owner === owner &&
  uuid(f.id) &&
  f.state === 'filled' &&
  Object.prototype.hasOwnProperty.call(convertModes, f.mode) &&
  validPair(f.pair) &&
  quantityText(f.pay) &&
  quantityText(f.receive) &&
  Number.isSafeInteger(f.atMs)
export function validConvertIntent(b) {
  switch (b?.kind) {
    case 'convert_accept':
      return (
        uuid(b.quote) &&
        typeof b.proof === 'string' &&
        b.proof.length <= 4500 &&
        /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]{43}$/.test(b.proof)
      )
    case 'convert_cancel':
    case 'convert_resume':
      return uuid(b.plan) && typeof b.revision === 'string' && /^[1-9]\d{0,18}$/.test(b.revision)
    case 'convert_plan':
      if (!validPair(b.pair) || !quantityText(b.quantity)) return false
      return b.mode === 'limit'
        ? quantityText(b.minimum) && [1, 3, 7, 30].includes(b.days)
        : b.mode === 'recurring' &&
            ['day', 'week', 'month'].includes(b.cadence) &&
            ['now', 'next'].includes(b.first ?? 'next')
    default:
      return false
  }
}
export function checkConvertAck(item, entry) {
  const { owner, body, quote } = entry
  if (body.kind === 'convert_accept')
    return (
      validFill(item, owner) &&
      item.mode === 'instant' &&
      item.quote === body.quote &&
      samePair(item.pair, quote?.pair) &&
      item.pay === quote.pay &&
      item.receive === quote.receive
    )
  if (!validPlan(item, owner)) return false
  if (body.kind === 'convert_plan')
    return (
      item.mode === body.mode &&
      samePair(item.pair, body.pair) &&
      new Exact(item.quantity).eq(body.quantity) &&
      (item.mode === 'limit'
        ? quantityText(item.minimum) &&
          new Exact(item.minimum).eq(body.minimum) &&
          item.expiresMs - item.createdMs === body.days * 86400000
        : item.cadence === body.cadence && item.first === (body.first || 'next'))
    )
  return (
    item.id === body.plan &&
    Number.isSafeInteger(Number(item.revision)) &&
    Number(item.revision) === Number(body.revision) + 1 &&
    (body.kind === 'convert_cancel'
      ? ['cancelled', 'expired'].includes(item.state)
      : body.kind === 'convert_resume' && item.state === 'active')
  )
}
