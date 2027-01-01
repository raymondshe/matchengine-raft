import Decimal from 'decimal.js'
import { venueSymbols } from './venueMarkets.js'
const D = Decimal.clone({ precision: 54 })
const money = (x) => typeof x === 'string' && /^(?:0|[1-9]\d{0,30})(?:\.\d{0,7}[1-9])?$/.test(x)
const positive = (x) => money(x) && x !== '0'
const uid = (x) => typeof x === 'string' && /^[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(x)
const seq = (x) => typeof x === 'string' && /^[1-9]\d{0,18}$/.test(x)
const time = (x) => Number.isSafeInteger(x) && x > 0
const hash = (x) => typeof x === 'string' && /^[a-f0-9]{64}$/.test(x)
const interval = 28800000
const end = (x) => time(x) && x % interval === 0
const rate = (x) =>
  typeof x === 'string' && /^-?(0|[1-9]\d*)(?:\.\d{1,6})?$/.test(x) && new D(x).abs().lte('.75')
const symbol = (x) => venueSymbols.perp.includes(x)
const source = (x) => ['funding', 'spot'].includes(x)
export const coverStates = {
  armed: '待结算',
  stopped: '已撤销',
  waived: '本期免收',
  blocked: '账户受限',
  device: '设备授权失效',
  no_charge: '无应付',
  sufficient: '合约余额充足',
  empty: '无可用补足额',
  partial: '部分补足',
  covered: '已足额补足'
}
export const coverName = (k) => coverStates[k] || k
export const coverWallet = (k) => (k === 'spot' ? '现货账户' : '资金账户')
export function coverAmount(x, allowZero = false) {
  const text = String(x ?? '').trim()
  if (!/^(?:\d{1,10}(?:\.\d{0,8})?|\.\d{1,8})$/.test(text)) return ''
  const n = new D(text)
  return n.lte(1e9) && (allowZero || n.gt(0)) ? n.toFixed() : ''
}
export const allowed = (cap, keep, free) => D.min(cap, D.max(0, new D(free).minus(keep))).toFixed()
function spec(s) {
  return (
    s &&
    symbol(s.symbol) &&
    end(s.endsMs) &&
    source(s.source) &&
    positive(s.cap) &&
    money(s.keep) &&
    new D(s.cap).lte(1e9) &&
    new D(s.keep).lte(1e9) &&
    (s.previous === '' || uid(s.previous))
  )
}
export function validGrant(c, owner, market = '') {
  if (
    !c ||
    !owner ||
    c.owner !== owner ||
    !seq(c.seq) ||
    !uid(c.id) ||
    !symbol(c.symbol) ||
    (market && c.symbol !== market) ||
    !end(c.endsMs) ||
    c.asset !== 'USDT' ||
    !source(c.source) ||
    !positive(c.cap) ||
    !money(c.keep) ||
    new D(c.cap).gt(1e9) ||
    new D(c.keep).gt(1e9) ||
    !time(c.armedMs) ||
    c.armedMs < c.endsMs - interval ||
    c.armedMs >= c.endsMs ||
    !money(c.amount) ||
    new D(c.amount).gt(c.cap) ||
    !Object.prototype.hasOwnProperty.call(coverStates, c.state)
  )
    return false
  const moved = c.amount !== '0'
  if (
    moved
      ? !seq(c.debit) || !seq(c.credit) || !new D(c.debit).plus(1).eq(c.credit)
      : c.debit !== null || c.credit !== null
  )
    return false
  if (c.state === 'armed' || c.state === 'stopped') {
    if (
      moved ||
      ![
        c.period,
        c.periodState,
        c.mark,
        c.ratePercent,
        c.expected,
        c.sourceBefore,
        c.futuresBefore,
        c.remaining
      ].every((v) => v === null)
    )
      return false
    return c.state === 'armed'
      ? c.closedMs === null
      : time(c.closedMs) && c.closedMs >= c.armedMs && c.closedMs < c.endsMs
  }
  if (
    !seq(c.period) ||
    !time(c.closedMs) ||
    c.closedMs < c.endsMs ||
    ![c.expected, c.remaining, c.sourceBefore, c.futuresBefore].every(money)
  )
    return false
  const gap = D.max(0, new D(c.expected).minus(c.futuresBefore))
  if (!gap.minus(c.amount).eq(c.remaining)) return false
  if (c.state === 'waived')
    return (
      !moved &&
      c.expected === '0' &&
      c.ratePercent === null &&
      ['coverage', 'closing_depth', 'mark'].includes(c.periodState)
    )
  if (c.periodState !== 'settled' || !positive(c.mark) || !rate(c.ratePercent)) return false
  if (c.state === 'device' || c.state === 'blocked') return !moved
  const draw = D.min(
    gap,
    allowed(c.cap, c.keep, c.sourceBefore),
    new D('92233720368.54775807').minus(c.futuresBefore)
  )
  const state =
    c.expected === '0'
      ? 'no_charge'
      : gap.isZero()
        ? 'sufficient'
        : draw.isZero()
          ? 'empty'
          : draw.eq(gap)
            ? 'covered'
            : 'partial'
  return c.state === state && draw.eq(c.amount)
}
export function validOverview(s, owner, pair) {
  if (
    !owner ||
    s?.owner !== owner ||
    s.symbol !== pair ||
    !symbol(pair) ||
    !end(s.endsMs) ||
    !time(s.serverMs) ||
    typeof s.possible !== 'boolean' ||
    typeof s.restricted !== 'boolean' ||
    !(s.previous === '' || uid(s.previous)) ||
    ![s.long, s.short, s.free?.funding, s.free?.futures, s.free?.spot].every(money) ||
    s.capPercent !== '0.75' ||
    !Number.isSafeInteger(s.samples) ||
    s.samples < 0 ||
    s.samples > 5760 ||
    s.required !== 5184 ||
    !(s.ratePercent === null || rate(s.ratePercent)) ||
    !(s.mark === null ? s.atCap === null : positive(s.mark) && money(s.atCap))
  )
    return false
  if (
    s.active !== null &&
    (!validGrant(s.active, owner, pair) ||
      s.active.id !== s.previous ||
      s.active.endsMs !== s.endsMs ||
      s.active.state !== 'armed' ||
      typeof s.active.deviceChanged !== 'boolean')
  )
    return false
  if (s.estimate === null) return !s.possible || s.mark === null || s.ratePercent === null
  const e = s.estimate
  return (
    !!e &&
    s.possible &&
    s.mark !== null &&
    s.ratePercent !== null &&
    [e.due, e.incoming, e.gap].every(money) &&
    D.max(0, new D(e.due).minus(s.free.futures)).eq(e.gap)
  )
}
export function validTerms(t, owner) {
  return (
    !!owner &&
    t?.owner === owner &&
    uid(t.id) &&
    spec(t.spec) &&
    Number.isSafeInteger(t.generation) &&
    t.generation >= 0 &&
    time(t.issuedMs) &&
    t.issuedMs >= t.spec.endsMs - interval &&
    t.issuedMs < t.expiresMs &&
    t.expiresMs === Math.min(t.issuedMs + 60000, t.spec.endsMs)
  )
}
export function validOffer(r, s, owner) {
  return (
    validTerms(r?.terms, owner) &&
    hash(r.stamp) &&
    r.serverMs === r.terms.issuedMs &&
    Object.keys(s).length === Object.keys(r.terms.spec).length &&
    Object.keys(s).every((k) => s[k] === r.terms.spec[k]) &&
    money(r.free) &&
    r.usable === allowed(s.cap, s.keep, r.free)
  )
}
export function validPending(p, owner) {
  if (
    !owner ||
    p?.owner !== owner ||
    typeof p.nonce !== 'string' ||
    !p.nonce.match(/^[a-zA-Z0-9.:_-]{12,96}$/) ||
    typeof p.key !== 'string' ||
    !symbol(p.symbol) ||
    !end(p.endsMs) ||
    !uid(p.id)
  )
    return false
  const b = p.body
  if (b?.kind === 'stop_funding_cover') return b.owner === owner && b.cover === p.id
  return (
    b?.kind === 'funding_cover' &&
    validTerms(b.terms, owner) &&
    hash(b.stamp) &&
    b.terms.id === p.id &&
    b.terms.spec.symbol === p.symbol &&
    b.terms.spec.endsMs === p.endsMs
  )
}
export function validAck(x, p) {
  return (
    x?.owner === p.owner &&
    x.cover === p.id &&
    x.operation === p.body.kind &&
    x.symbol === p.symbol &&
    x.endsMs === p.endsMs &&
    time(x.atMs) &&
    x.atMs < p.endsMs &&
    (p.body.kind === 'stop_funding_cover' ||
      (x.atMs >= p.body.terms.issuedMs && x.atMs < p.body.terms.expiresMs))
  )
}
