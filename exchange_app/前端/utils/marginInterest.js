import Decimal from 'decimal.js'
import { venueSymbols } from './venueMarkets.js'
const D = Decimal.clone({ precision: 55 })
const money = (v) => typeof v === 'string' && /^(0|[1-9]\d{0,29})(?:\.\d{0,7}[1-9])?$/.test(v)
const seq = (v) => typeof v === 'string' && /^[1-9]\d{0,18}$/.test(v)
const id = (v) =>
  typeof v === 'string' && /^(?:[a-f0-9]{32}|[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12})$/.test(v)
const time = (v) => Number.isSafeInteger(v) && v > 0
export const interestActions = { opening: '期初结转', borrow: '借入', repay: '还款' }

function validSummary(s) {
  if (
    !s ||
    !Number.isSafeInteger(s.count) ||
    s.count < 0 ||
    !time(s.asOf) ||
    s.annualPercent !== 6 ||
    (s.count ? !time(s.updated) || s.updated > s.asOf : s.updated !== null) ||
    ![s.principal, s.opening, s.paid, s.booked, s.pending, s.accrued, s.due, s.next24h].every(money)
  )
    return false
  const day = new D(s.principal).mul(s.annualPercent).div(36500)
  return (
    new D(s.booked).plus(s.pending).eq(s.accrued) &&
    new D(s.accrued).plus(s.opening).eq(new D(s.paid).plus(s.due)) &&
    new D(s.pending).lte(s.due) &&
    day.minus(s.next24h).abs().lt('0.00000001') &&
    (s.count > 0 || [s.principal, s.opening, s.paid, s.accrued].every((v) => v === '0'))
  )
}
function validEntry(v, symbol, asset) {
  if (
    v?.symbol !== symbol ||
    v.asset !== asset ||
    !seq(v.seq) ||
    !id(v.id) ||
    !time(v.created) ||
    typeof v.source !== 'string' ||
    ![v.amount, v.principalPart, v.principalAfter, v.opening, v.before, v.after, v.paid, v.accrued].every(
      money
    ) ||
    v.amount === '0' ||
    (v.batch !== null && !id(v.batch)) ||
    (v.order !== null && !id(v.order)) ||
    (v.source === 'wallet_repay') !== (v.batch !== null) ||
    !new D(v.principalPart).plus(v.paid).plus(v.opening).eq(v.amount) ||
    !new D(v.opening).plus(v.before).plus(v.accrued).eq(new D(v.paid).plus(v.after))
  )
    return false
  if (v.state === 'opening')
    return (
      v.source === 'migration' &&
      v.movement === null &&
      v.before === '0' &&
      v.paid === '0' &&
      v.accrued === '0' &&
      v.principalAfter === v.principalPart
    )
  if (!seq(v.movement) || v.opening !== '0') return false
  if (v.state === 'borrow') return v.paid === '0' && new D(v.principalAfter).gte(v.principalPart)
  return v.state === 'repay' && (v.principalPart === '0' || v.after === '0')
}
export function validInterest(r, owner, symbol, asset, reference = '', anchor = '') {
  if (
    !owner ||
    r?.owner !== owner ||
    !venueSymbols.margin.includes(symbol) ||
    ![symbol, 'USDT'].includes(asset) ||
    r.symbol !== symbol ||
    r.asset !== asset ||
    !validSummary(r.summary) ||
    !Array.isArray(r.items) ||
    r.items.length > r.summary.count ||
    (reference && (r.items.length > 1 || r.next !== null)) ||
    (r.next !== null && (!seq(r.next) || r.next !== r.items[r.items.length - 1]?.seq))
  )
    return false
  let newer,
    upper = anchor
  const ids = new Set()
  for (const v of r.items) {
    if (
      !validEntry(v, symbol, asset) ||
      ids.has(v.id) ||
      (reference && v.id !== reference) ||
      (upper && !new D(v.seq).lt(upper))
    )
      return false
    if (newer) {
      if (
        newer.before !== v.after ||
        newer.state === 'opening' ||
        !new D(v.principalAfter)
          .plus(newer.state === 'repay' ? '-' + newer.principalPart : newer.principalPart)
          .eq(newer.principalAfter)
      )
        return false
    } else if (
      !anchor &&
      !reference &&
      (r.summary.principal !== v.principalAfter || !new D(v.after).plus(r.summary.pending).eq(r.summary.due))
    )
      return false
    ids.add(v.id)
    upper = v.seq
    newer = v
  }
  return !!(reference || anchor || r.items.length || !r.summary.count)
}
