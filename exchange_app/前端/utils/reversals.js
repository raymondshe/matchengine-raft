import Decimal from 'decimal.js'
import sha256 from 'js-sha256'

const D = Decimal.clone({ precision: 58 })
const levels = [1, 2, 3, 5, 10]
export const bands = [50, 100, 300, 500, 1000]
export const leverages = levels
export const direction = { long: '多仓', short: '空仓' }
export const coins = ['BTC', 'ETH', 'BNB', 'SOL']
const id = (x) => typeof x === 'string' && /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(x)
const seq = (x) => typeof x === 'string' && /^[1-9]\d{0,18}$/.test(x)
const hex = (x) => typeof x === 'string' && /^[a-f0-9]{64}$/.test(x)
const money = (x) => typeof x === 'string' && /^(?:0|[1-9]\d{0,16})(?:\.\d{1,8})?$/.test(x)
const signed = (x) => typeof x === 'string' && money(x.startsWith('-') ? x.slice(1) : x)
const positive = (x) => money(x) && new D(x).gt(0)
const time = (x) => Number.isSafeInteger(x) && x > 0
const canonical = (v) =>
  JSON.stringify(v, (_, x) =>
    x && typeof x === 'object' && !Array.isArray(x)
      ? Object.fromEntries(Object.entries(x).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)))
      : x
  )
export function reversalBand(mark, bps) {
  if (!positive(mark) || !bands.includes(bps)) return null
  const m = new D(mark)
  const low = m
    .mul(10000 - bps)
    .div(10000)
    .toDP(2, D.ROUND_CEIL)
  const high = D.min('1000000000', m.mul(10000 + bps).div(10000)).toDP(2, D.ROUND_FLOOR)
  return low.lte(high) && low.gt(0) ? [low.toFixed(), high.toFixed()] : null
}
export function validPosition(info, owner, contract) {
  return (
    !!owner &&
    info?.owner === owner &&
    id(contract) &&
    contract === info.contract &&
    coins.includes(info.symbol) &&
    ['long', 'short'].includes(info.side) &&
    (info.leverage === null || levels.includes(info.leverage)) &&
    [info.quantity, info.entry, info.margin].every(positive) &&
    money(info.free) &&
    (info.blocked ? typeof info.blocked === 'string' : info.mark?.fresh === true && positive(info.mark.price))
  )
}
// Shared by single-lot reversal and same-direction reductions.
export { id, seq, hex, money, signed, positive, time, canonical }
export function validLeg(l, t) {
  if (
    !l ||
    ![l.quote, l.average, l.best, l.worst, l.margin].every(positive) ||
    ![l.fee, l.waived, l.bnbFee, l.xlanRefund, l.vipUsdt, l.vipBnb].every(money) ||
    !signed(l.pnl) ||
    !signed(l.xlanDelta) ||
    !hex(l.levels) ||
    !Number.isInteger(l.count) ||
    l.count < 1 ||
    l.count > 64
  )
    return false
  const lo = D.min(l.best, l.worst),
    hi = D.max(l.best, l.worst)
  return (
    lo.gte(t.low) &&
    hi.lte(t.high) &&
    new D(l.average).gte(lo) &&
    new D(l.average).lte(hi) &&
    new D(l.best).eq(t.direction === 'long' ? lo : hi) &&
    new D(l.xlanRefund).plus(l.vipUsdt).lte(l.fee) &&
    new D(l.vipBnb).lte(l.bnbFee)
  )
}
export function validTerms(t, owner) {
  if (
    !owner ||
    t?.owner !== owner ||
    !id(t.id) ||
    !id(t.request?.contract) ||
    !coins.includes(t.symbol) ||
    !levels.includes(t.request.leverage) ||
    !(t.priorLeverage === null || levels.includes(t.priorLeverage)) ||
    ![t.priorTrigger, t.nearestTrigger].every((x) => x === null || positive(x)) ||
    !['short', 'long'].includes(t.side) ||
    t.direction !== (t.side === 'short' ? 'long' : 'short') ||
    ![t.quantity, t.entry, t.mark, t.price, t.high, t.low].every(positive) ||
    ![t.freeBefore, t.freeAfter, t.heldBefore, t.heldAfter].every(money) ||
    !time(t.quotedMs) ||
    t.expiresMs !== t.quotedMs + 45000 ||
    !time(t.observedMs) ||
    t.observedMs > t.quotedMs ||
    t.quotedMs - t.observedMs > 90000 ||
    !hex(t.revision) ||
    !(t.feeRevision === '0' || seq(t.feeRevision)) ||
    !Number.isInteger(t.takerPpm) ||
    t.takerPpm < 0 ||
    t.takerPpm > 1000000 ||
    !['off', 'auto', 'alert'].includes(t.guard) ||
    ![t.stops, t.entryProtections].every((n) => Number.isSafeInteger(n) && n >= 0) ||
    !validLeg(t.close, t) ||
    !validLeg(t.open, t) ||
    t.open.pnl !== '0'
  )
    return false
  const b = reversalBand(t.mark, t.request.bandBps)
  return (
    !!b &&
    b[0] === t.low &&
    b[1] === t.high &&
    t.price === b[t.side === 'long' ? 0 : 1] &&
    new D(t.heldBefore).gte(t.close.margin) &&
    new D(t.heldBefore).minus(t.close.margin).plus(t.open.margin).eq(t.heldAfter) &&
    new D(t.freeBefore)
      .plus(t.close.margin)
      .plus(t.close.pnl)
      .minus(t.close.fee)
      .minus(t.open.margin)
      .minus(t.open.fee)
      .eq(t.freeAfter)
  )
}
export function validPreview(p, owner, req, lot) {
  const t = p?.terms
  return (
    validTerms(t, owner) &&
    hex(p.stamp) &&
    time(p.serverMs) &&
    t.quotedMs <= p.serverMs &&
    p.serverMs < t.expiresMs &&
    canonical(req) === canonical(t.request) &&
    validPosition(lot, owner, req.contract) &&
    !lot.blocked &&
    t.side === lot.side &&
    t.symbol === lot.symbol &&
    t.quantity === lot.quantity &&
    t.entry === lot.entry &&
    t.close.margin === lot.margin &&
    t.priorLeverage === lot.leverage &&
    t.priorTrigger === lot.ownTrigger
  )
}
export function reversalCommand(q) {
  return { kind: 'position_reverse', contract: q.terms.request.contract, terms: q.terms, stamp: q.stamp }
}
export function validReversal(r, owner, approval) {
  const t = r?.terms
  if (
    !validTerms(t, owner) ||
    r.owner !== owner ||
    r.contract !== t.request.contract ||
    r.symbol !== t.symbol ||
    r.id !== t.id ||
    r.direction !== t.direction ||
    r.quantity !== t.quantity ||
    !time(r.createdMs) ||
    r.createdMs < t.quotedMs ||
    r.createdMs >= t.expiresMs ||
    !id(r.closeOrder) ||
    !id(r.openOrder) ||
    r.closeOrder === r.openOrder ||
    ![r.before, r.between, r.after, r.closeFirst, r.closeLast, r.openFirst, r.openLast].every(seq) ||
    new D(r.before).gt(r.between) ||
    new D(r.between).gte(r.after) ||
    new D(r.closeFirst).gt(r.closeLast) ||
    new D(r.closeLast).gte(r.openFirst) ||
    !Array.isArray(r.lots) ||
    r.lots.length !== t.open.count ||
    new Set(r.lots.map((x) => x?.id)).size !== r.lots.length ||
    (approval && canonical(t) !== canonical(approval))
  )
    return false
  let qty = new D(0),
    margin = new D(0),
    weight = new D(0),
    cash = new D(0)
  const prices = [],
    triggers = []
  for (const [i, l] of r.lots.entries()) {
    if (
      !id(l?.id) ||
      !(l.ownTrigger === null || positive(l.ownTrigger)) ||
      l.id === r.contract ||
      !seq(l.fill) ||
      ![l.quantity, l.entry, l.margin].every(positive) ||
      new D(l.entry).lt(t.low) ||
      new D(l.entry).gt(t.high) ||
      (i && new D(r.lots[i - 1].fill).gte(l.fill))
    )
      return false
    if (l.ownTrigger !== null) triggers.push(l.ownTrigger)
    qty = qty.plus(l.quantity)
    margin = margin.plus(l.margin)
    const value = new D(l.quantity).mul(l.entry)
    weight = weight.plus(value)
    cash = cash.plus(value.toDP(8, D.ROUND_FLOOR))
    prices.push('[' + [l.entry, l.quantity].map((x) => new D(x).mul('1e8').toFixed()).join(',') + ']')
  }
  return (
    t.nearestTrigger ===
      (triggers.length
        ? (t.direction === 'short' ? D.min(...triggers) : D.max(...triggers)).toFixed()
        : null) &&
    r.lots[0].fill === r.openFirst &&
    r.lots.at(-1).fill === r.openLast &&
    qty.eq(t.quantity) &&
    margin.eq(t.open.margin) &&
    cash.eq(t.open.quote) &&
    weight.div(qty).toDP(8, D.ROUND_HALF_UP).eq(t.open.average) &&
    sha256('[' + prices.join(',') + ']') === t.open.levels
  )
}
export function validReversalPage(p, owner, reference = '', symbol = '') {
  return (
    p?.owner === owner &&
    p.scope === 'mine' &&
    Array.isArray(p.items) &&
    p.items.length <= 20 &&
    (p.next === null || (p.items.length === 20 && p.next === p.items[19]?.seq)) &&
    p.items.every(
      (r, i) =>
        validReversal(r, owner) &&
        seq(r.seq) &&
        (!i || new D(r.seq).lt(p.items[i - 1].seq)) &&
        (!symbol || r.symbol === symbol) &&
        (!reference ||
          [r.id, r.contract, r.openOrder, r.closeOrder, ...r.lots.map((x) => x.id)].includes(reference))
    )
  )
}
