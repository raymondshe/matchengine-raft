import Decimal from 'decimal.js'

const unrestricted = { min: 0, max: null }
const uint = n => Number.isInteger(n) && n >= 0 && n <= 4294967295
const count = n => typeof n === 'string' && /^(0|[1-9]\d{0,18})$/.test(n) && new Decimal(n).lte('9223372036854775807')
export function validLimits(limits) {
  return !!limits && uint(limits.min) && (limits.max === null || (uint(limits.max) && limits.max >= limits.min))
}
export function sameLimits(a, b) {
  if (a === undefined) a = unrestricted
  if (b === undefined) b = unrestricted
  return validLimits(a) && validLimits(b) && a.min === b.min && a.max === b.max
}
export function limitsLabel(limits) {
  if (limits === undefined || sameLimits(limits, unrestricted)) return '不限成交单数'
  if (!validLimits(limits)) return '成交条件待核对'
  if (limits.max === 0) return '新手专享 · 已成交 0 单'
  if (limits.max === null) return '累计成交至少 ' + limits.min + ' 单'
  if (limits.min === 0) return '累计成交最多 ' + limits.max + ' 单'
  return limits.min === limits.max ? '累计成交 ' + limits.min + ' 单' : '累计成交 ' + limits.min + '–' + limits.max + ' 单'
}
export function experienceForm(limits) {
  if (limits !== undefined && !validLimits(limits)) throw Error('广告成交条件无效，请刷新')
  const { min, max } = limits || unrestricted
  return { limitMode: max === 0 ? 'beginner' : (min || max !== null) ? 'range' : 'all',
    minCompleted: min ? String(min) : '', maxCompleted: max === null || max === 0 ? '' : String(max) }
}
export function formLimits(form) {
  if (form.limitMode === 'all') return { ...unrestricted }
  if (form.limitMode === 'beginner') return { min: 0, max: 0 }
  if (form.limitMode !== 'range') throw Error('请选择交易对手条件')
  const read = (value, fallback) => {
    const s = String(value).trim()
    if (!s) return fallback
    if (!/^\d{1,10}$/.test(s) || !uint(Number(s))) throw Error('成交单数须为 0 至 4294967295 的整数')
    return Number(s)
  }
  const limits = { min: read(form.minCompleted, 0), max: read(form.maxCompleted, null) }
  if (!validLimits(limits)) throw Error('最高成交单数须大于或等于最低单数')
  if (sameLimits(limits, unrestricted)) throw Error('请填写成交上限或下限，或选择「不限」')
  return limits
}
function eligible(total, limits) {
  const n = new Decimal(total)
  return n.gte(limits.min) && (limits.max === null || n.lte(limits.max))
}
export function validMarketExperience(page, viewer, tradable, beginner) {
  if (!Array.isArray(page.items)) return false
  const total = page.completedOrders
  if (viewer) {
    if (total !== undefined && !count(total)) return false
    if ((tradable || beginner) && total === undefined) return false
    if ((page.tradableOnly ?? false) !== tradable || (page.beginnerOnly ?? false) !== beginner) return false
  } else if (total !== undefined || page.tradableOnly !== undefined || page.beginnerOnly !== undefined) return false
  return page.items.every(ad => {
    const l = ad.orderLimits
    if (l !== undefined && !validLimits(l)) return false
    if (l && viewer) {
      if (!count(total) || ad.experienceEligible !== eligible(total, l)) return false
    } else if (ad.experienceEligible !== undefined) return false
    if (l?.max === 0 && total !== '0' && (!viewer || ad.owner !== viewer)) return false
    if (beginner && (l?.max !== 0 || total !== '0')) return false
    if (!tradable) return ad.tradableQuantity === undefined
    if (ad.owner === viewer || ad.tradeRestriction || ad.experienceEligible === false ||
        typeof ad.tradableQuantity !== 'string' || !/^\d+(\.\d{1,6})?$/.test(ad.tradableQuantity)) return false
    const cap = new Decimal(ad.tradableQuantity)
    return cap.gt(0) && cap.gte(ad.minimum) && cap.lte(ad.remaining) && cap.lte(ad.maximum)
  })
}
export function validExperienceReceipt(order) {
  const r = order.experienceAtOrder
  if (r === undefined) return order.offerQuote?.orderLimits === undefined
  if (!r || r.eligible !== true || !validLimits(r.limits) || sameLimits(r.limits, unrestricted)) return false
  if (order.offerQuote?.orderLimits !== undefined && !sameLimits(order.offerQuote.orderLimits, r.limits)) return false
  const taker = order.adSide === 'sell' ? 'buyer' : 'seller'
  if (order.role !== taker) return r.completed === undefined
  return count(r.completed) && eligible(r.completed, r.limits)
}
