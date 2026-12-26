import Decimal from 'decimal.js'
import {
  coins,
  leverages,
  id,
  seq,
  hex,
  money,
  signed,
  positive,
  time,
  canonical,
  validLeg,
  reversalBand
} from './reversals.js'
const D = Decimal.clone({ precision: 58 })
export const allocations = { oldest: '先开先平', newest: '后开先平', proportional: '等比例' }
const count = (x) => Number.isSafeInteger(x) && x > 0
const side = (x) => x === 'long' || x === 'short'
const validQty = (x) => money(x) && new D(x).mod('0.0001').isZero()
export const groupKey = (x) => x.symbol + '-' + x.direction
export function validGroups(r, owner) {
  return (
    !!owner &&
    r?.owner === owner &&
    time(r.serverMs) &&
    r.maxOrders === 32 &&
    Array.isArray(r.items) &&
    r.items.length <= 8 &&
    r.items.every(
      (g) =>
        g &&
        coins.includes(g.symbol) &&
        side(g.direction) &&
        count(g.positions) &&
        [g.average, g.margin, g.quantity].every(positive) &&
        g.step === '0.0001' &&
        [g.locked, g.available, g.quantity].every(validQty) &&
        new D(g.available).plus(g.locked).eq(g.quantity) &&
        typeof g.risk === 'boolean' &&
        (g.mark === null ? g.pnl === null : positive(g.mark) && signed(g.pnl) && time(g.observedMs))
    ) &&
    new Set(r.items.map(groupKey)).size === r.items.length
  )
}
export function estimate(available, q) {
  if (!validQty(available) || !q) return ''
  if (q.percent !== undefined) {
    if (q.quantity !== undefined || !count(q.percent) || q.percent > 100) return ''
    return new D(available).mul(q.percent).div(100).toDP(4, D.ROUND_FLOOR).toFixed()
  }
  if (typeof q.quantity !== 'string' || !/^(?:[0-9]{1,10}(?:\.\d{0,4})?|\.\d{1,4})$/.test(q.quantity))
    return ''
  return new D(q.quantity).toFixed()
}
export function validTerms(t, owner) {
  const q = t?.request
  if (
    !owner ||
    owner !== t?.owner ||
    !q ||
    !id(t.id) ||
    !coins.includes(q.symbol) ||
    !side(q.direction) ||
    !Object.keys(allocations).includes(q.allocation) ||
    !count(t.positions) ||
    !hex(t.revision) ||
    !(t.feeRevision === '0' || seq(t.feeRevision)) ||
    !Number.isInteger(t.takerPpm) ||
    t.takerPpm < 0 ||
    t.takerPpm > 1000000 ||
    !time(t.quotedMs) ||
    !time(t.observedMs) ||
    t.expiresMs !== t.quotedMs + 45000 ||
    t.observedMs > t.quotedMs ||
    t.quotedMs - t.observedMs > 90000 ||
    ![t.size, t.available, t.quantity, t.remaining].every(validQty) ||
    !positive(t.quantity) ||
    estimate(t.available, q) !== t.quantity ||
    new D(t.available).gt(t.size) ||
    new D(t.quantity).gt(t.available) ||
    !new D(t.size).minus(t.quantity).eq(t.remaining) ||
    ![t.heldBefore, t.heldAfter, t.freeBefore, t.freeAfter].every(money) ||
    !signed(t.net) ||
    !Array.isArray(t.lines) ||
    !t.lines.length ||
    t.lines.length > Math.min(32, t.positions)
  )
    return false
  const bounds = reversalBand(t.mark, q.bandBps)
  if (
    !bounds ||
    t.low !== bounds[0] ||
    t.high !== bounds[1] ||
    t.price !== bounds[q.direction === 'long' ? 0 : 1]
  )
    return false
  // validLeg uses the direction of the trade. Closing a long executes a sell.
  const range = { low: t.low, high: t.high, direction: q.direction === 'long' ? 'short' : 'long' }
  const v = t.total
  if (
    !validLeg(v, range) ||
    !new D(v.margin).plus(v.pnl).minus(v.fee).eq(t.net) ||
    !new D(t.freeBefore).plus(t.net).eq(t.freeAfter) ||
    !new D(t.heldBefore).minus(v.margin).eq(t.heldAfter)
  )
    return false
  const contracts = new Set()
  for (const [i, l] of t.lines.entries()) {
    if (
      !id(l?.contract) ||
      contracts.has(l.contract) ||
      !time(l.opened) ||
      !positive(l.marginBefore) ||
      !positive(l.entry) ||
      !(l.leverage === null || leverages.includes(l.leverage)) ||
      !['auto', 'alert', 'off'].includes(l.guard) ||
      !Number.isSafeInteger(l.stops) ||
      l.stops < 0 ||
      !validLeg(l.close, range) ||
      ![l.size, l.available, l.quantity, l.remaining].every(validQty) ||
      !positive(l.quantity) ||
      new D(l.available).gt(l.size) ||
      new D(l.quantity).gt(l.available) ||
      !new D(l.size).minus(l.quantity).eq(l.remaining) ||
      new D(l.close.margin).gt(l.marginBefore) ||
      (l.remaining === '0' && l.close.margin !== l.marginBefore) ||
      (i < t.lines.length - 1 && q.allocation !== 'proportional' && l.available !== l.quantity) ||
      (i > 0 &&
        (q.allocation === 'newest' ? l.opened > t.lines[i - 1].opened : l.opened < t.lines[i - 1].opened))
    )
      return false
    contracts.add(l.contract)
  }
  const sum = (f) => t.lines.reduce((a, l) => a.plus(f(l)), new D(0))
  return (
    sum((l) => l.quantity).eq(t.quantity) &&
    sum((l) => l.size).lte(t.size) &&
    sum((l) => l.available).lte(t.available) &&
    [
      'count',
      'quote',
      'margin',
      'pnl',
      'fee',
      'waived',
      'bnbFee',
      'xlanDelta',
      'xlanRefund',
      'vipUsdt',
      'vipBnb'
    ].every((k) => sum((l) => l.close[k]).eq(v[k])) &&
    t.lines[0].close.best === v.best &&
    t.lines[t.lines.length - 1].close.worst === v.worst
  )
}
export function validPreview(p, owner, req, group) {
  const t = p?.terms
  return (
    validTerms(t, owner) &&
    hex(p.stamp) &&
    time(p.serverMs) &&
    t.quotedMs <= p.serverMs &&
    p.serverMs < t.expiresMs &&
    canonical(req) === canonical(t.request) &&
    group &&
    groupKey(group) === groupKey(req) &&
    t.positions === group.positions &&
    t.size === group.quantity &&
    t.available === group.available
  )
}
export const reduceCommand = (q) => ({
  kind: 'position_reduce',
  symbol: q.terms.request.symbol,
  terms: q.terms,
  stamp: q.stamp
})
export function validReduction(r, owner, approval) {
  const t = r?.terms
  return (
    validTerms(t, owner) &&
    r.owner === owner &&
    r.id === t.id &&
    r.symbol === t.request.symbol &&
    r.direction === t.request.direction &&
    r.quantity === t.quantity &&
    time(r.createdMs) &&
    r.createdMs >= t.quotedMs &&
    r.createdMs < t.expiresMs &&
    seq(r.before) &&
    seq(r.after) &&
    new D(r.before).lt(r.after) &&
    Array.isArray(r.orders) &&
    r.orders.length === t.lines.length &&
    r.orders.every(id) &&
    new Set(r.orders).size === r.orders.length &&
    (!approval || canonical(approval) === canonical(t))
  )
}
export function validPage(p, owner, reference, market) {
  return (
    p?.owner === owner &&
    p.scope === 'mine' &&
    Array.isArray(p.items) &&
    p.items.length <= 20 &&
    (p.next === null || (p.items.length === 20 && p.next === p.items[19]?.seq)) &&
    p.items.every(
      (r, i) =>
        validReduction(r, owner) &&
        seq(r.seq) &&
        (!i || new D(r.seq).lt(p.items[i - 1].seq)) &&
        (!market || r.symbol === market) &&
        (!reference || [r.id, ...r.orders, ...r.terms.lines.map((l) => l.contract)].includes(reference))
    )
  )
}
