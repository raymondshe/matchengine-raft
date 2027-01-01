import Decimal from 'decimal.js'
import { dropCoins } from './xlanDrops.js'
const D = Decimal.clone({ precision: 76 })
export const states = { open: '进行中', paused: '已暂停投入', paying: '结算中', completed: '已结算' }
export const actions = { stake: '投入', redeem: '赎回', settle: '到期结算' }
const has = (o, k) => Object.prototype.hasOwnProperty.call(o, k)
const id = (x) => typeof x === 'string' && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(x)
const seq = (x) => typeof x === 'string' && /^[1-9]\d{0,18}$/.test(x)
const weight = (x) => typeof x === 'string' && /^(0|[1-9]\d{0,26})$/.test(x)
const time = (x) => Number.isSafeInteger(x) && x > 0
const money = (x) => typeof x === 'string' && /^(0|[1-9]\d{0,11})(?:\.\d{1,8})?$/.test(x)
const positive = (x) => money(x) && new D(x).gt(0)
const count = (x) => Number.isSafeInteger(x) && x >= 0
const nullable = (x) => x === null || seq(x)
export function maxAmount(pool, available, action) {
  if (!pool?.mine || !money(available) || !money(pool.mine.position) || !positive(pool.cap)) return '0'
  return action === 'redeem'
    ? pool.mine.position
    : D.max(0, D.min(available, new D(pool.cap).minus(pool.mine.position))).toFixed()
}
export function normalize(value, limit) {
  const v = String(value).trim()
  if (!/^(?:\d{1,9}(?:\.\d{0,8})?|\.\d{1,8})$/.test(v) || !money(limit)) return ''
  const n = new D(v)
  return n.gt(0) && n.lte(limit) ? n.toFixed() : ''
}
export function projected(budget, mine, total) {
  if (!money(budget) || !weight(mine) || !weight(total) || new D(mine).gt(total)) return null
  return total === '0' ? '0' : new D(budget).mul(mine).div(total).toDP(8, D.ROUND_FLOOR).toFixed()
}
export function estimateLabel(p) {
  if (!p.mine.member && ['completed', 'paying'].includes(p.state)) return '本期未参与'
  if (p.mine.settled) return p.mine.estimate === '0' ? '本期无奖励' : '现货已到账'
  return p.state === 'paying' ? '等待结算' : '按当前权重试算'
}
export function percent(mine, total) {
  if (total === '0' || mine === '0') return '0%'
  const n = new D(mine).times(100).div(total).toDP(4, D.ROUND_FLOOR)
  return n.eq(0) ? '<0.0001%' : n.toFixed() + '%'
}
function page(p, owner) {
  return (
    !!owner &&
    p?.owner === owner &&
    p.scope === 'mine' &&
    time(p.serverMs) &&
    Array.isArray(p.items) &&
    p.items.length <= 20 &&
    p.items.every(
      (x, i) =>
        id(x?.id) && seq(x.seq) && (!i || new D(x.seq).lt(p.items[i - 1].seq)) && dropCoins.includes(x.asset)
    ) &&
    new Set(p.items.map((x) => x.id)).size === p.items.length &&
    (p.next === null || (p.items.length === 20 && p.next === p.items[19].seq))
  )
}
export function validPools(p, owner, asset = '', pool = '') {
  if (
    !page(p, owner) ||
    'balances' in p ||
    !money(p.available) ||
    !money(p.locked) ||
    new D(p.available).plus(p.locked).gt('100000000')
  )
    return false
  let held = new D(0)
  for (const x of p.items) {
    const m = x.mine
    if (
      !has(states, x.state) ||
      !m ||
      'sponsor' in x ||
      'policy' in x ||
      (asset && asset !== x.asset) ||
      (pool && pool !== x.id) ||
      !positive(x.budget) ||
      !positive(x.cap) ||
      new D(x.cap).gt('100000000') ||
      !money(x.paid) ||
      !money(x.returned) ||
      !money(x.locked) ||
      !time(x.startMs) ||
      !time(x.endMs) ||
      !time(x.atMs) ||
      x.endMs <= x.startMs ||
      (x.endMs - x.startMs) % 60000 !== 0 ||
      x.endMs - x.startMs > 2592000000 ||
      x.atMs < x.startMs ||
      x.atMs > x.endMs ||
      !count(x.done) ||
      !count(x.participants) ||
      x.done > x.participants ||
      !weight(x.totalWeight) ||
      !weight(m.weight) ||
      !money(m.position) ||
      new D(m.position).gt(x.cap) ||
      (m.member !== null && (x.participants === 0 || m.joinedMs > x.atMs)) ||
      new D(m.position).gt(x.locked) ||
      !money(m.estimate) ||
      projected(x.budget, m.weight, x.totalWeight) !== m.estimate ||
      typeof m.settled !== 'boolean' ||
      (m.member === null
        ? m.joinedMs !== null || m.last !== null || m.position !== '0' || m.weight !== '0' || m.settled
        : !id(m.member) ||
          !id(m.last) ||
          !time(m.joinedMs) ||
          m.joinedMs < x.startMs ||
          m.joinedMs >= x.endMs) ||
      (m.settled && m.position !== '0') ||
      new D(x.paid).plus(x.returned).gt(x.budget)
    )
      return false
    if (x.state === 'completed') {
      if (
        !time(x.completedMs) ||
        x.completedMs < x.endMs ||
        x.atMs !== x.endMs ||
        x.done !== x.participants ||
        x.locked !== '0' ||
        !new D(x.paid).plus(x.returned).eq(x.budget) ||
        (m.member && !m.settled)
      )
        return false
    } else if (
      x.completedMs !== null ||
      x.returned !== '0' ||
      (x.state === 'paying' ? x.atMs !== x.endMs : x.atMs >= x.endMs || x.paid !== '0' || x.done || m.settled)
    )
      return false
    held = held.plus(m.position)
  }
  return held.lte(p.locked)
}
export function validEvent(e, owner, terms) {
  if (
    !owner ||
    e?.owner !== owner ||
    !id(e.id) ||
    !id(e.pool) ||
    !seq(e.seq) ||
    !dropCoins.includes(e.asset) ||
    !time(e.atMs) ||
    !has(actions, e.action) ||
    !money(e.position) ||
    !weight(e.weight) ||
    !money(e.paid) ||
    typeof e.delta !== 'string' ||
    !money(e.delta.replace(/^-/, '')) ||
    e.debit !== null ||
    !nullable(e.lockMove) ||
    !nullable(e.credit) ||
    (e.delta === '0') !== (e.lockMove === null) ||
    (e.paid === '0') !== (e.credit === null)
  )
    return false
  const d = new D(e.delta)
  if (
    e.action === 'settle'
      ? e.position !== '0' || d.gt(0)
      : e.paid !== '0' || d.eq(0) || (e.action === 'stake') !== d.gt(0)
  )
    return false
  return (
    !terms ||
    (validTerms(terms, owner) &&
      terms.id === e.id &&
      terms.pool === e.pool &&
      terms.asset === e.asset &&
      terms.action === e.action &&
      terms.amount === d.abs().toFixed() &&
      e.position === terms.remaining &&
      e.atMs >= terms.quotedMs &&
      e.atMs < terms.expiresMs)
  )
}
export function validHistory(p, owner, reference = '', pool = '') {
  return (
    page(p, owner) &&
    p.items.every(
      (e) => validEvent(e, owner) && (!reference || e.id === reference) && (!pool || e.pool === pool)
    )
  )
}
export function validTerms(t, owner) {
  if (
    !owner ||
    t?.owner !== owner ||
    !id(t.id) ||
    !id(t.pool) ||
    !id(t.policy) ||
    !['stake', 'redeem'].includes(t.action) ||
    !dropCoins.includes(t.asset) ||
    ![t.amount, t.budget, t.cap].every(positive) ||
    ![t.available, t.locked, t.position, t.remaining].every(money) ||
    !time(t.minutes) ||
    t.minutes > 43200 ||
    !time(t.endMs) ||
    !time(t.quotedMs) ||
    t.quotedMs >= t.endMs ||
    t.expiresMs !== Math.min(t.endMs, t.quotedMs + 90000) ||
    (t.revision !== '' && !id(t.revision)) ||
    new D(t.position).gt(t.locked) ||
    new D(t.position).gt(t.cap) ||
    new D(t.cap).gt('100000000') ||
    new D(t.remaining).gt(t.cap) ||
    new D(t.available).plus(t.locked).gt('100000000')
  )
    return false
  const v = new D(t.amount)
  return t.action === 'stake'
    ? v.lte(t.available) && v.plus(t.position).eq(t.remaining)
    : v.plus(t.remaining).eq(t.position)
}
export function validPreview(q, owner, request, pool, accounts) {
  const t = q?.terms
  return (
    validTerms(t, owner) &&
    typeof q.stamp === 'string' &&
    /^[a-f0-9]{64}$/.test(q.stamp) &&
    q.authenticatorRequired === false &&
    time(q.serverMs) &&
    t.quotedMs <= q.serverMs &&
    q.serverMs < t.expiresMs &&
    request.action === t.action &&
    request.amount === t.amount &&
    request.pool === t.pool &&
    t.pool === pool.id &&
    t.asset === pool.asset &&
    t.budget === pool.budget &&
    t.endMs === pool.endMs &&
    t.minutes * 60000 === pool.endMs - pool.startMs &&
    (t.action !== 'stake' || pool.state === 'open') &&
    t.cap === pool.cap &&
    t.position === pool.mine.position &&
    t.revision === (pool.mine.last || '') &&
    t.locked === accounts.locked &&
    t.available === accounts.available
  )
}
export const commandBody = (q) => ({ kind: 'launch_' + q.terms.action, terms: q.terms, stamp: q.stamp })
export function validPending(p, owner) {
  return (
    !!owner &&
    p?.owner === owner &&
    validTerms(p.body?.terms, owner) &&
    p.body.kind === 'launch_' + p.body.terms.action &&
    Object.keys(p.body).length === 3 &&
    typeof p.body.stamp === 'string' &&
    /^[a-f0-9]{64}$/.test(p.body.stamp) &&
    typeof p.key === 'string' &&
    !!p.key &&
    typeof p.nonce === 'string' &&
    /^[-\w]{12,96}$/.test(p.nonce)
  )
}
