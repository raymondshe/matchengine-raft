import Decimal from 'decimal.js'
import sha256 from 'js-sha256'
const D = Decimal.clone({ precision: 60 })
export const coolingMarkets = { futures: '合约开仓', margin: '杠杆借款' }
export const periods = [1, 3, 7, 30]
const kind = 'trade_cooling'
const day = 86400000
const market = (m) => ['futures', 'margin'].includes(m)
const id = (s) => typeof s === 'string' && /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(s)
const number = (s) => typeof s === 'string' && /^(?:0|[1-9]\d{0,10})(?:\.\d{1,8})?$/.test(s)
const hash = (s) => typeof s === 'string' && /^[0-9a-f]{64}$/.test(s)
const count = (v) => Number.isSafeInteger(v) && v >= 0
const time = (v) => count(v) && v > 0 && v < 253400000000000
const seq = (v) => typeof v === 'string' && /^[1-9]\d{0,18}$/.test(v)
export const beijing = (ms) =>
  time(ms) ? new Date(ms + 28800000).toISOString().slice(0, 19).replace('T', ' ') : '—'
export function remaining(ms) {
  const s = Math.ceil(Math.max(0, ms) / 1000)
  const n = Math.floor(s / 86400)
  const field = (v) => String(v).padStart(2, '0')
  return (
    (n ? n + ' 天 ' : '') +
    field(Math.floor(s / 3600) % 24) +
    ':' +
    field(Math.floor(s / 60) % 60) +
    ':' +
    field(s % 60)
  )
}
function impact(i, m) {
  if (!i || !count(i.orders) || !count(i.conditions) || !number(i.release) || !hash(i.fingerprint))
    return false
  return (
    (i.twap === undefined ||
      (m === 'futures' &&
        Array.isArray(i.twap) &&
        i.twap.length > 0 &&
        i.twap.length <= 12 &&
        i.twap.every(
          (a) =>
            Array.isArray(a) &&
            a.length === 4 &&
            id(a[0]) &&
            ['BTC', 'ETH', 'BNB', 'SOL'].includes(a[1]) &&
            ['buy', 'sell'].includes(a[2]) &&
            count(a[3])
        ) &&
        new Set(i.twap.map((a) => a[0])).size === i.twap.length)) &&
    (m !== 'margin' || (!i.orders && !i.conditions)) &&
    (i.orders > 0 || i.release === '0') &&
    (i.orders + i.conditions > 0 || i.fingerprint === sha256('[]'))
  )
}
export function validTerms(t, owner) {
  return (
    !!owner &&
    t?.owner === owner &&
    market(t.market) &&
    periods.includes(t.days) &&
    time(t.previewMs) &&
    t.expiresMs === t.previewMs + 60000 &&
    impact(t.impact, t.market)
  )
}
export function validLine(v) {
  return (
    id(v?.id) &&
    ['BTC', 'ETH', 'BNB', 'SOL'].includes(v.symbol) &&
    ['buy', 'sell'].includes(v.side) &&
    number(v.price) &&
    new D(v.price).gt(0) &&
    number(v.quantity) &&
    new D(v.quantity).gt(0) &&
    number(v.held) &&
    (v.kind === 'order'
      ? v.state === 'open'
      : v.kind === 'conditional' && ['armed', 'queued'].includes(v.state) && v.held === '0')
  )
}
export function matches(items, i) {
  if (
    !Array.isArray(items) ||
    !i ||
    items.length !== i.orders + i.conditions ||
    !items.every(validLine) ||
    new Set(items.map((x) => x.id)).size !== items.length
  )
    return false
  if (
    items.filter((x) => x.kind === 'order').length !== i.orders ||
    !items.reduce((n, v) => n.plus(v.held), new D(0)).eq(i.release)
  )
    return false
  const sorted = items.map((v) =>
    Object.fromEntries(
      ['held', 'id', 'kind', 'price', 'quantity', 'side', 'state', 'symbol'].map((key) => [key, v[key]])
    )
  )
  return sha256(JSON.stringify(sorted)) === i.fingerprint
}
export function validPreview(r, owner, m, days) {
  return (
    validTerms(r?.terms, owner) &&
    r.terms.market === m &&
    r.terms.days === days &&
    r.terms.previewMs === r.serverMs &&
    hash(r.stamp) &&
    matches(r.items, r.terms.impact)
  )
}
export function coolingBody(q) {
  return { kind, terms: q.terms, stamp: q.stamp }
}
export function validPending(q, owner) {
  return (
    q?.owner === owner &&
    q.body?.kind === kind &&
    validTerms(q.body.terms, owner) &&
    hash(q.body.stamp) &&
    typeof q.key === 'string' &&
    typeof q.nonce === 'string' &&
    /^[-A-Za-z0-9_:.]{12,96}$/.test(q.nonce)
  )
}
function validPeriod(r) {
  return (
    id(r?.id) &&
    market(r.market) &&
    periods.includes(r.days) &&
    time(r.startedMs) &&
    r.untilMs === r.startedMs + r.days * day
  )
}
export function validReceipt(r, owner, t) {
  if (
    !owner ||
    !validPeriod(r) ||
    r.kind !== kind ||
    r.owner !== owner ||
    !impact(r.impact, r.market) ||
    !(r.impact.release === '0' ? r.movement === null : seq(r.movement))
  )
    return false
  if (!t) return true
  return (
    validTerms(t, owner) &&
    r.market === t.market &&
    r.days === t.days &&
    t.previewMs <= r.startedMs &&
    r.startedMs < t.expiresMs &&
    JSON.stringify(r.impact.twap) === JSON.stringify(t.impact.twap) &&
    ['orders', 'conditions', 'release', 'fingerprint'].every((k) => r.impact[k] === t.impact[k])
  )
}
export function validPage(p, owner) {
  const active = p?.active
  return (
    p?.scope === 'mine' &&
    !!owner &&
    p.owner === owner &&
    time(p.serverMs) &&
    time(active?.serverMs) &&
    Object.keys(coolingMarkets).every(
      (k) =>
        active[k] === null ||
        (validPeriod(active[k]) && active[k].market === k && active[k].untilMs > active.serverMs)
    ) &&
    Array.isArray(p.items) &&
    p.items.length <= 20 &&
    p.items.every(
      (v, i) => validReceipt(v, owner) && seq(v.seq) && (!i || new D(v.seq).lt(p.items[i - 1].seq))
    ) &&
    (p.next === null || (p.items.length === 20 && p.next === p.items[19].seq))
  )
}
