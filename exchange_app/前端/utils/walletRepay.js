import Decimal from 'decimal.js'
import { venueSymbols } from './venueMarkets.js'
const D = Decimal.clone({ precision: 55 })
const money = (x) => typeof x === 'string' && /^(0|[1-9]\d{0,10})(?:\.\d{0,7}[1-9])?$/.test(x)
const seq = (x) => typeof x === 'string' && /^[1-9]\d{0,18}$/.test(x)
const time = (x) => Number.isSafeInteger(x) && x > 0
const id = (x) => typeof x === 'string' && /^[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(x)
const hash = (x) => typeof x === 'string' && /^[a-f0-9]{64}$/.test(x)
const positive = (x) => money(x) && x !== '0'
const pair = (x) => venueSymbols.margin.includes(x?.symbol) && [x.symbol, 'USDT'].includes(x.asset)
export const accountNames = { margin: '本逐仓', spot: '现货', funding: '资金' }
const mapped = (s, p) => (s === 'margin' ? 'margin:' + p.symbol : s)
const sources = (s) =>
  Array.isArray(s) &&
  s.length > 0 &&
  s.length <= 3 &&
  s.every((v) => Object.prototype.hasOwnProperty.call(accountNames, v)) &&
  new Set(s).size === s.length
export const loanKey = (x) => x.symbol + '/' + x.asset
const lines = (xs) =>
  Array.isArray(xs) &&
  xs.length > 0 &&
  xs.length <= 8 &&
  xs.every(pair) &&
  new Set(xs.map(loanKey)).size === xs.length
export function amountInput(input, limit) {
  const raw = String(input).trim()
  if (!/^(?:\d{1,10}(?:\.\d{0,8})?|\.\d{1,8})$/.test(raw) || !positive(limit)) return ''
  const x = new D(raw)
  return x.gt(0) && x.lte(limit) && x.lte('1000000000') ? x.toFixed() : ''
}
export function outstanding(accounts, first) {
  const pairs = venueSymbols.margin.slice().sort((a, b) => Number(b === first) - Number(a === first))
  return pairs.flatMap((symbol) =>
    ['USDT', symbol].flatMap((asset) => {
      const x = accounts?.[symbol]?.assets?.[asset]
      return positive(x?.owed) &&
        [x.principal, x.interest, x.free].every(money) &&
        new D(x.principal).plus(x.interest).eq(x.owed)
        ? [{ symbol, asset, principal: x.principal, interest: x.interest, free: x.free, owed: x.owed }]
        : []
    })
  )
}
export function accountTotals(lines, receipt = false) {
  const grouped = new Map()
  for (const row of lines) {
    for (const draw of receipt ? row.parts : row.draws) {
      if (draw.limit === '0') continue
      const key = draw.wallet + '/' + row.asset
      const previous = grouped.get(key) || { wallet: draw.wallet, asset: row.asset, amount: '0', limit: '0' }
      grouped.set(key, {
        ...previous,
        amount: new D(previous.amount).plus(draw.amount).toFixed(),
        limit: new D(previous.limit).plus(draw.limit).toFixed()
      })
    }
  }
  return [...grouped.values()]
}
export function specMatches(a, b) {
  return (
    sources(a?.sources) &&
    sources(b?.sources) &&
    a.sources.join('/') === b.sources.join('/') &&
    lines(a.items) &&
    lines(b.items) &&
    a.items.length === b.items.length &&
    a.items.every(
      (r, i) =>
        loanKey(r) === loanKey(b.items[i]) &&
        r.amount === b.items[i].amount &&
        (r.amount === 'all' || r.amount === 'interest' || positive(r.amount))
    )
  )
}
// The ledger carries sub-atomic interest to the next second. Without its private
// carry, only the floor and ceiling of this interval are possible.
function validAccrual(row, endInterest, from, to) {
  const seconds = Math.floor(to / 1000) - Math.floor(from / 1000)
  const atoms = new D(row.principal).times(100000000).times(6).times(seconds)
  const delta = new D(endInterest).minus(row.interest).times(100000000)
  const denominator = 365 * 86400 * 100
  const minimum = atoms.dividedToIntegerBy(denominator)
  return delta.eq(minimum) || (!atoms.mod(denominator).isZero() && delta.eq(minimum.plus(1)))
}
export function validTerms(t, owner, request) {
  if (
    !owner ||
    t?.owner !== owner ||
    !id(t.id) ||
    !hash(t.revision) ||
    !time(t.quotedMs) ||
    t.expiresMs !== t.quotedMs + 60000 ||
    !specMatches(t.spec, request || t.spec) ||
    !lines(t.rows) ||
    t.rows.length !== t.spec.items.length
  )
    return false
  const free = new Map()
  for (const [i, r] of t.rows.entries()) {
    const s = t.spec.items[i]
    if (
      loanKey(s) !== loanKey(r) ||
      ![r.amount, r.limit].every(positive) ||
      ![r.principal, r.interest, r.interestCap, r.shortfall].every(money) ||
      !validAccrual(r, r.interestCap, t.quotedMs, t.expiresMs - 1) ||
      !Array.isArray(r.draws) ||
      r.draws.length !== t.spec.sources.length
    )
      return false
    const owed = new D(r.principal).plus(r.interest)
    if (
      s.amount === 'all'
        ? !owed.eq(r.amount) || !new D(r.principal).plus(r.interestCap).eq(r.limit)
        : s.amount === 'interest'
          ? r.amount !== r.interest || r.limit !== r.interestCap
          : r.amount !== s.amount || r.limit !== r.amount || owed.lt(r.amount)
    )
      return false
    for (const [j, d] of r.draws.entries()) {
      if (
        d?.wallet !== mapped(t.spec.sources[j], s) ||
        ![d.free, d.amount, d.limit].every(money) ||
        new D(d.amount).gt(d.limit)
      )
        return false
      const key = d.wallet + '/' + s.asset
      if (free.has(key) && !free.get(key).eq(d.free)) return false
      free.set(key, new D(d.free))
    }
  }
  // Match the server's two-pass allocation, including the shared USDT balance.
  const missing = t.rows.map(() => new D(0))
  for (const reserve of [false, true]) {
    for (const [i, r] of t.rows.entries()) {
      let need = reserve ? new D(r.limit).minus(r.amount) : new D(r.amount)
      for (const d of r.draws) {
        const key = d.wallet + '/' + r.asset,
          left = free.get(key),
          used = D.min(left, need)
        if (!(reserve ? new D(d.limit).minus(d.amount) : new D(d.amount)).eq(used)) return false
        free.set(key, left.minus(used))
        need = need.minus(used)
      }
      missing[i] = missing[i].plus(need)
    }
  }
  return t.rows.every((r, i) => missing[i].eq(r.shortfall)) && t.covered === missing.every((x) => x.isZero())
}
export const validPreview = (q, owner, spec) =>
  validTerms(q?.terms, owner, spec) &&
  time(q.serverMs) &&
  q.terms.quotedMs <= q.serverMs &&
  q.serverMs < q.terms.expiresMs &&
  (q.terms.covered ? hash(q.stamp) : q.stamp === null)
export const commandBody = (q) => ({ kind: 'wallet_repay', terms: q.terms, stamp: q.stamp })
export function validPending(p, owner) {
  return (
    !!owner &&
    p?.owner === owner &&
    p.body?.kind === 'wallet_repay' &&
    Object.keys(p.body).length === 3 &&
    hash(p.body.stamp) &&
    validTerms(p.body.terms, owner) &&
    p.body.terms.covered &&
    typeof p.nonce === 'string' &&
    /^[-\w]{12,96}$/.test(p.nonce) &&
    typeof p.key === 'string' &&
    !!p.key
  )
}
export function validReceipt(r, owner, t) {
  if (
    !owner ||
    r?.owner !== owner ||
    !id(r.id) ||
    !seq(r.seq) ||
    !time(r.atMs) ||
    !time(r.quotedMs) ||
    r.quotedMs > r.atMs ||
    r.atMs >= r.quotedMs + 60000 ||
    !sources(r.sources) ||
    !lines(r.items)
  )
    return false
  if (
    t &&
    (!validTerms(t, owner) ||
      !t.covered ||
      r.id !== t.id ||
      r.quotedMs !== t.quotedMs ||
      r.sources.join('/') !== t.spec.sources.join('/') ||
      r.items.length !== t.rows.length)
  )
    return false
  let cleared = 0
  const postings = new Set(),
    refs = new Set()
  const add = (n) => seq(n) && !postings.has(n) && !!postings.add(n)
  for (const [i, p] of r.items.entries()) {
    if (
      !id(p.repayment) ||
      refs.has(p.repayment) ||
      !add(p.movement) ||
      !positive(p.paid) ||
      !positive(p.limit) ||
      ![p.principal, p.interest, p.principalAfter, p.interestAfter].every(money) ||
      !new D(p.principal).plus(p.interest).eq(p.paid) ||
      new D(p.paid).gt(p.limit) ||
      (p.principal !== '0' && p.interestAfter !== '0') ||
      !Array.isArray(p.parts) ||
      p.parts.length !== r.sources.length
    )
      return false
    refs.add(p.repayment)
    if (p.principalAfter === '0' && p.interestAfter === '0') cleared++
    else if (p.target === 'all') return false
    if (p.target === 'interest') {
      if (p.principal !== '0' || p.interestAfter !== '0' || p.interest !== p.paid) return false
    } else if (p.target !== 'all' && (p.target !== p.paid || p.limit !== p.target)) return false
    const row = t?.rows[i]
    if (row) {
      const accrued = new D(p.interest).plus(p.interestAfter)
      if (
        loanKey(row) !== loanKey(p) ||
        p.target !== t.spec.items[i].amount ||
        p.limit !== row.limit ||
        new D(p.paid).lt(row.amount) ||
        !new D(p.principal).plus(p.principalAfter).eq(row.principal) ||
        !validAccrual(row, accrued, t.quotedMs, r.atMs) ||
        accrued.gt(row.interestCap)
      )
        return false
    }
    let sum = new D(0),
      cap = new D(0),
      extra = row ? new D(p.paid).minus(row.amount) : null
    for (const [j, d] of p.parts.entries()) {
      if (
        d?.wallet !== mapped(r.sources[j], p) ||
        !money(d.amount) ||
        !money(d.limit) ||
        new D(d.amount).gt(d.limit)
      )
        return false
      if (r.sources[j] === 'margin' || d.amount === '0') {
        if (d.debit !== null || d.credit !== null) return false
      } else if (
        !add(d.debit) ||
        !add(d.credit) ||
        !new D(d.debit).plus(1).eq(d.credit) ||
        new D(d.credit).gte(p.movement)
      )
        return false
      if (row) {
        const allowed = row.draws[j]
        const more = D.min(extra, new D(allowed.limit).minus(allowed.amount))
        if (allowed.limit !== d.limit || !more.plus(allowed.amount).eq(d.amount)) return false
        extra = extra.minus(more)
      }
      sum = sum.plus(d.amount)
      cap = cap.plus(d.limit)
    }
    if (!sum.eq(p.paid) || !cap.eq(p.limit)) return false
  }
  return cleared === r.cleared
}
export function validPage(p, owner, reference = '', symbol = '') {
  return (
    !!owner &&
    p?.owner === owner &&
    p.scope === 'mine' &&
    Array.isArray(p.items) &&
    p.items.length <= 20 &&
    p.items.every(
      (x, i) =>
        validReceipt(x, owner) &&
        (!i || new D(p.items[i - 1].seq).gt(x.seq)) &&
        (!reference || x.id === reference || x.items.some((r) => r.repayment === reference)) &&
        (!symbol || x.items.some((r) => r.symbol === symbol))
    ) &&
    new Set(p.items.map((x) => x.id)).size === p.items.length &&
    (p.next === null || (p.items.length === 20 && p.next === p.items[19].seq))
  )
}
