import Decimal from 'decimal.js'
import { quantityStep, venueSymbols } from './venueMarkets.js'
const N = Decimal.clone({ precision: 64 })
const positiveId = (s) => typeof s === 'string' && /^[1-9]\d{0,18}$/.test(s)
function amount(s) {
  if (typeof s !== 'string' || !/^(?:\d{1,10}(?:\.\d{1,8})?|\.\d{1,8})$/.test(s) || new N(s).gt('1000000000'))
    throw Error('请输入有效的数量和价格')
  return new N(s)
}
export function icebergPlan(symbol, quantity, price, display, limit = 10) {
  if (!venueSymbols.spot.includes(symbol) || !Number.isSafeInteger(limit) || limit < 2 || limit > 10)
    throw Error('请刷新冰山委托规则')
  const step = quantityStep('spot', symbol)
  const q = amount(quantity),
    p = amount(price)
  if (!q.gt(0) || !p.gt(0) || !q.mod(step).isZero() || !p.mod('0.01').isZero())
    throw Error('请核对总量步长和限价')
  if (!display) throw Error('请输入单次展示量')
  const peak = amount(display)
  if (!peak.gt(0) || peak.gte(q)) throw Error('展示量须大于零且小于委托总量')
  if (!peak.mod(step).isZero()) throw Error('展示量须是 ' + step + ' ' + symbol + ' 的整数倍')
  const parts = q.div(peak).ceil().toNumber()
  if (parts > limit) throw Error('最多分 ' + limit + ' 段，请提高展示量')
  if (peak.mul(p).lt(5)) throw Error('单次展示金额至少 5 USDT')
  return {
    icebergQty: peak.toFixed(),
    parts,
    tail: q.minus(peak.mul(parts - 1)).toFixed(),
    hidden: q.minus(peak).toFixed(),
    cash: p.mul(q).toFixed()
  }
}
export function splitPeak(symbol, quantity, price, n) {
  if (![2, 5, 10].includes(n)) return ''
  try {
    const step = new N(quantityStep('spot', symbol)),
      q = amount(quantity)
    const peak = q.div(step).div(n).ceil().mul(step).toFixed()
    return icebergPlan(symbol, quantity, price, peak).parts === n ? peak : ''
  } catch {
    return ''
  }
}
export function addIceberg(body, peak, limit) {
  if (
    body.kind !== 'order' ||
    body.venue !== 'spot' ||
    body.intent !== 'open' ||
    body.followUp ||
    body.pegPriceType ||
    !['limit', 'limit_maker'].includes(body.type) ||
    (body.timeInForce && !['GTC','GTD'].includes(body.timeInForce)) ||
    (body.timeInForce==='GTD' && (body.type!=='limit' || !Number.isSafeInteger(body.goodTillDate) || body.goodTillDate<=0 || body.goodTillDate%1000!==0))
  )
    throw Error('冰山委托仅支持固定限价，可选 GTC、GTD 或只挂单')
  const plan = icebergPlan(body.symbol, body.quantity, body.price, peak, limit)
  return { ...body, kind: 'iceberg_order', icebergQty: plan.icebergQty }
}
function expected(q, peak, left, active) {
  const used = q.minus(left)
  if (used.lt(0)) throw Error('余量超过总量')
  const visible = active ? N.min(left, peak.minus(used.mod(peak))) : new N(0)
  return {
    visibleQty: visible.toFixed(),
    hiddenQty: active ? left.minus(visible).toFixed() : '0',
    part: N.min(q.div(peak).ceil(), used.div(peak).floor().plus(1)).toNumber()
  }
}
export function validIceberg(order, r = order) {
  try {
    const v = r.iceberg
    const peak = amount(v.icebergQty),
      q = amount(order.quantity),
      left = amount(r.remaining)
    const plan = icebergPlan(order.symbol, order.quantity, order.price, v.icebergQty)
    if (
      order.venue !== 'spot' ||
      !['GTC', 'GTD', 'POST_ONLY'].includes(r.timeInForce) ||
      (r.timeInForce==='GTD' && (!Number.isSafeInteger(r.goodTillDate) || r.goodTillDate<=0 || r.goodTillDate%1000!==0 || order.goodTillDate!==r.goodTillDate)) ||
      !['limit', 'limit_maker'].includes(order.type) ||
      order.quoteOrderQty ||
      order.pegPriceType ||
      order.followUp ||
      (order.icebergQty != null &&
        (order.icebergQty !== v.icebergQty ||
          r.timeInForce !== (order.type === 'limit_maker' ? 'POST_ONLY' : order.timeInForce || 'GTC'))) ||
      plan.parts !== v.parts ||
      v.icebergQty !== plan.icebergQty ||
      (r.state === 'open' && !left.gt(0)) ||
      !left.mod(quantityStep('spot', order.symbol)).isZero()
    )
      return false
    const now = expected(q, peak, left, r.state === 'open')
    if (now.part !== v.part || now.visibleQty !== v.visibleQty || now.hiddenQty !== v.hiddenQty) return false
    if (v.refills == null) return true
    if (!Array.isArray(v.refills) || v.refills.length >= plan.parts) return false
    let part = 1,
      prior = q
    for (const row of v.refills) {
      const rest = amount(row.remaining),
        view = expected(q, peak, rest, true)
      if (
        !Number.isSafeInteger(row.atMs) ||
        row.atMs <= 0 ||
        row.part <= part ||
        row.part > v.part ||
        row.part !== view.part ||
        view.visibleQty !== row.visibleQty ||
        !rest.gt(0) ||
        rest.gte(prior) ||
        rest.lt(left) ||
        !rest.mod(quantityStep('spot', order.symbol)).isZero() ||
        !(
          (positiveId(row.fill) && row.prevention === null) ||
          (positiveId(row.prevention) && row.fill === null)
        )
      )
        return false
      if (row.fill !== null && (row.part !== part + 1 || !q.minus(rest).mod(peak).isZero())) return false
      part = row.part
      prior = rest
    }
    return r.state === 'expired_in_match' || part === v.part
  } catch {
    return false
  }
}
