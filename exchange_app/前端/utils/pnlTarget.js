import Decimal from 'decimal.js'
import { symbols, uid } from './twap.js'
import { validFeeRates } from './tradeFees.js'

const D = Decimal.clone({ precision: 60 })
export const sources = { mark: '标记价', contract: '本站最新成交价' }
export const durations = [1, 7, 30, 90]
export const targetStates = {
  armed: '监控中',
  profit: '止盈触发',
  loss: '止损触发',
  cancelled: '已取消',
  changed: '持仓变化',
  expired: '已到期',
  replaced: '已修改',
  restricted: '账户受限',
  manual: '手动全平',
  fees: '费率变化'
}
export const executionStates = { running: '平仓中', done: '执行结束', stopped: '执行停止' }
export const summary = (s) =>
  [s?.profit ? '止盈 +' + s.profit : '', s?.loss ? '止损 −' + s.loss : ''].filter(Boolean).join('  /  ')
export const signed = (v) => (v == null ? '—' : (new D(v).gt(0) ? '+' : '') + v)
export const color = (v) => (!v || v === '0' ? '' : v[0] === '-' ? 'down' : 'up')
const count = (v) => Number.isSafeInteger(v) && v >= 0
const ms = (v) => count(v) && v > 0 && v < 253400000000000
const numeric = (x) => typeof x === 'string' && /^(?:0|[1-9]\d{0,30})(?:\.\d{1,8})?$/.test(x)
const amount = (x) => numeric(x) && new D(x).gt(0) && new D(x).lte('1000000000')
const profit = (x) => typeof x === 'string' && numeric(x.replace(/^-/, ''))
const digest = (v) => typeof v === 'string' && /^[0-9a-f]{64}$/.test(v)
const seq = (v) => typeof v === 'string' && /^[1-9]\d{0,18}$/.test(v)
const maybeId = (v) => v === null || uid(v)
export function normalize(d) {
  const field = (value) => {
    const t = (value ?? '').trim()
    if (!t) return null
    if (!/^(?:\d{1,10}(?:\.\d{0,8})?|\.\d{1,8})$/.test(t) || !amount(new D(t).toFixed()))
      throw Error('请输入大于 0 的金额，最多 8 位小数，最高 10 亿 USDT')
    return new D(t).toFixed()
  }
  const s = {
    source: d.source,
    profit: field(d.profit),
    loss: field(d.loss),
    days: d.days,
    previous: d.previous ?? null
  }
  if (!s.profit && !s.loss) throw Error('至少填写一项止盈或止损金额')
  if (!validSpec(s)) throw Error('请重新选择触发价格和有效期')
  return s
}
function validSpec(s) {
  return (
    !!s &&
    Object.hasOwn(sources, s.source) &&
    durations.includes(s.days) &&
    maybeId(s.previous) &&
    (s.profit !== null || s.loss !== null) &&
    [s.profit, s.loss].every((v) => v === null || amount(v))
  )
}
export function threshold(s, v) {
  if (s.profit && new D(v).gte(s.profit)) return 'profit'
  if (s.loss && new D(v).lte(new D(s.loss).neg())) return 'loss'
  return null
}
export function distance(s, v) {
  if (!s || v == null) return {}
  const gap = (x) => D.max(x, 0).toFixed()
  return {
    profit: s.profit ? gap(new D(s.profit).minus(v)) : null,
    loss: s.loss ? gap(new D(s.loss).plus(v)) : null
  }
}
function frame(a, source) {
  if (
    !a ||
    !ms(a.atMs) ||
    !profit(a.total) ||
    !count(a.lots) ||
    !a.lots ||
    !Array.isArray(a.items) ||
    !a.items.length ||
    a.items.length > 8
  )
    return false
  let total = new D(0),
    n = 0
  const seen = new Set()
  const fresh = (t) => ms(t) && t <= a.atMs && a.atMs - t <= 90000
  for (const i of a.items) {
    if (
      !i ||
      !symbols.includes(i.symbol) ||
      !['long', 'short'].includes(i.side) ||
      seen.has(i.symbol + i.side) ||
      !count(i.lots) ||
      !i.lots ||
      !numeric(i.quantity) ||
      new D(i.quantity).isZero() ||
      !numeric(i.margin) ||
      !profit(i.pnl) ||
      ![i.price, i.mark, i.bound].every(amount) ||
      !fresh(i.atMs) ||
      !fresh(i.markMs)
    )
      return false
    if (source === 'contract' ? !seq(i.fill) : i.fill !== null || i.price !== i.mark || i.atMs !== i.markMs)
      return false
    const m = new D(i.mark),
      long = i.side === 'long',
      spread = m.div(10).toDP(8, D.ROUND_DOWN)
    const bound = long
      ? m.minus(spread).toDP(2, D.ROUND_UP)
      : D.min('1000000000', m.plus(spread)).toDP(2, D.ROUND_DOWN)
    if (!bound.eq(i.bound)) return false
    seen.add(i.symbol + i.side)
    total = total.plus(i.pnl)
    n += i.lots
  }
  return total.eq(a.total) && n === a.lots
}
const fees = (map, f) =>
  !!map &&
  Object.keys(map).length === new Set(f.items.map((i) => i.symbol)).size &&
  f.items.every((i) => validFeeRates(map[i.symbol]))
const pending = (r) => !!r && [r.orders, r.conditions, r.twap].every(count) && numeric(r.reserve)
export function validReview(r, owner, spec) {
  const t = r?.terms,
    s = t?.spec,
    b = t?.snapshot
  return (
    uid(owner) &&
    t?.owner === owner &&
    uid(t.id) &&
    digest(r.stamp) &&
    validSpec(s) &&
    ['source', 'days', 'profit', 'loss', 'previous'].every((k) => s[k] === spec?.[k]) &&
    ms(t.previewMs) &&
    r.serverMs === t.previewMs &&
    t.expiresMs === t.previewMs + 60000 &&
    digest(b?.positions) &&
    digest(b.revision) &&
    pending(b.pending) &&
    frame(b.frame, s.source) &&
    b.frame.atMs <= t.previewMs &&
    !threshold(s, b.frame.total) &&
    fees(b.fees, b.frame)
  )
}
export function validRow(r, owner) {
  if (
    !uid(owner) ||
    r?.owner !== owner ||
    !uid(r.id) ||
    !validSpec(r) ||
    !Object.hasOwn(targetStates, r.state) ||
    typeof r.reason !== 'string' ||
    !ms(r.createdMs) ||
    r.expiresMs !== r.createdMs + r.days * 86400000 ||
    !maybeId(r.replacement) ||
    (r.state === 'replaced') !== !!r.replacement ||
    !frame(r.initial, r.source) ||
    threshold(r, r.initial.total) ||
    !fees(r.fees, r.initial) ||
    !count(r.residual) ||
    (r.state === 'armed' ? r.finishedMs !== null : !ms(r.finishedMs))
  )
    return false
  if (!['profit', 'loss'].includes(r.state))
    return r.trigger === null && r.batch === null && r.execution === null && r.residual === 0
  if (
    !uid(r.batch) ||
    !Object.hasOwn(executionStates, r.execution) ||
    !count(r.orders) ||
    !count(r.conditions) ||
    !numeric(r.release) ||
    !frame(r.trigger, r.source) ||
    threshold(r, r.trigger.total) !== r.state ||
    r.trigger.lots !== r.initial.lots ||
    r.trigger.atMs > r.finishedMs ||
    r.finishedMs >= r.expiresMs
  )
    return false
  return (
    r.trigger.items.length === r.initial.items.length &&
    r.trigger.items.every((i) =>
      r.initial.items.some(
        (j) => j.symbol === i.symbol && j.side === i.side && j.quantity === i.quantity && j.lots === i.lots
      )
    )
  )
}
export function validList(r, owner, reference = '') {
  const u = r?.status
  return (
    r?.owner === owner &&
    r.actor === owner &&
    r.scope === 'mine' &&
    ms(r.serverMs) &&
    maybeId(u?.active) &&
    count(u.lots) &&
    pending(u.pending) &&
    ['mark', 'contract'].every((k) => {
      const missing = k === 'mark' ? u.missingMark : u.missingContract
      return (
        Array.isArray(missing) &&
        missing.every((x) => symbols.includes(x)) &&
        (!u.lots || missing.length ? u[k] === null : frame(u[k], k) && u[k].lots === u.lots)
      )
    }) &&
    (r.next === null || seq(r.next)) &&
    Array.isArray(r.items) &&
    new Set(r.items.map((x) => x?.id)).size === r.items.length &&
    r.items.every(
      (x) =>
        validRow(x, owner) &&
        (!reference || x.id === reference) &&
        (x.state === 'armed') === (u.active === x.id)
    )
  )
}
export function validPending(p, owner) {
  const b = p?.body
  if (
    !uid(owner) ||
    p?.owner !== owner ||
    typeof p.key !== 'string' ||
    typeof p.nonce !== 'string' ||
    !/^[-A-Za-z0-9_:.]{12,96}$/.test(p.nonce)
  )
    return false
  return b?.kind === 'pnl_target'
    ? validReview({ ...b, serverMs: b.terms?.previewMs }, owner, b.terms?.spec)
    : b?.kind === 'pnl_target_cancel' && uid(b.id)
}
export function validReply(r, p) {
  return (
    validPending(p, p?.owner) &&
    r?.owner === p.owner &&
    r.kind === p.body.kind &&
    r.id === (p.body.terms?.id ?? p.body.id) &&
    ms(r.atMs)
  )
}
