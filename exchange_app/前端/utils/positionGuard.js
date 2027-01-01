import Decimal from 'decimal.js'
import { venueSymbols } from './venueMarkets.js'
import { levels } from './positionLeverage.js'

const D = Decimal.clone({ precision: 64 })
export const guardModes = { off: '关闭', alert: '仅提醒', auto: '自动追加' }
export const guardStates = {
  warning: '保证金预警',
  added: '已自动追加',
  alert: '已触及维持线',
  limit: '剩余额度不足',
  balance: '可用余额不足',
  stale: '标记价已过期',
  depleted: '仓位权益耗尽',
  paired: '双方触线',
  restricted: '追加受限'
}
export const guardSide = (r) => (r.side === 'long' ? '多仓' : '空仓')
export const uuid = (s) => typeof s === 'string' && /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(s)
const own = (m, k) => Object.prototype.hasOwnProperty.call(m, k)
const money = (x) => typeof x === 'string' && /^(0|[1-9]\d{0,30})(\.\d{1,8})?$/.test(x)
const positive = (x) => money(x) && new D(x).gt(0)
const seq = (x) => typeof x === 'string' && /^[1-9]\d{0,18}$/.test(x)
const time = (t) => Number.isSafeInteger(t) && t > 0
const bound = (p) => p === null || positive(p)
const budget = (x) => money(x) && new D(x).lte('1000000000')
const remaining = (cap, spent) => D.max(0, new D(cap).minus(spent))
const base = (s, owner) =>
  !!owner &&
  s?.owner === owner &&
  uuid(s.contract) &&
  ['long', 'short'].includes(s.side) &&
  venueSymbols.perp.includes(s.symbol) &&
  positive(s.entry) &&
  positive(s.quantity) &&
  (s.leverage === null || levels.includes(s.leverage))
const limits = (p) =>
  own(guardModes, p.mode) &&
  budget(p.cap) &&
  budget(p.spent) &&
  budget(p.keepFree) &&
  (p.mode === 'auto' ? positive(p.cap) : p.cap === '0' && p.keepFree === '0')

function measure(s, mark, margin) {
  const delta = new D(mark).minus(s.entry).times(s.quantity).toDP(8, D.ROUND_DOWN)
  const equity = new D(margin).plus(s.side === 'long' ? delta : delta.negated())
  const v = new D(mark).times(s.quantity)
  const maintenance = v.div(200).toDP(8, D.ROUND_DOWN)
  const warning = v.div(100).toDP(8, D.ROUND_DOWN)
  return {
    equity,
    maintenance,
    warning,
    level: equity.lte(maintenance) ? 'critical' : equity.lte(warning) ? 'warning' : 'normal',
    ratio: equity.gt(0) ? maintenance.times(100).div(equity).toFixed(2, D.ROUND_CEIL) : null
  }
}
function matches(x, r) {
  return (
    x.equity.toFixed() === r.equity && x.maintenance.toFixed() === r.maintenance && x.ratio === r.ratioPercent
  )
}
export function validSnapshot(s, owner, contract) {
  const p = s?.policy
  if (
    !p ||
    !base(s, owner) ||
    s.contract !== contract ||
    !money(s.margin) ||
    !money(s.free) ||
    !bound(s.ownTrigger) ||
    !bound(s.warningPrice) ||
    !(p.revision === '0' || seq(p.revision)) ||
    !/^[a-f0-9]{64}$/.test(p.stamp) ||
    !limits(p) ||
    !money(p.remaining) ||
    !remaining(p.cap, p.spent).eq(p.remaining) ||
    typeof p.revoked !== 'boolean' ||
    (p.revoked && p.mode !== 'off') ||
    (p.mode === 'auto' && (!s.leverage || new D(p.cap).lt(p.spent))) ||
    !(s.blocked === null || typeof s.blocked === 'string')
  )
    return false
  if (!s.mark?.fresh) return s.risk === null && !!s.blocked
  if (s.mark.fresh !== true || !time(s.mark.atMs) || !positive(s.mark.price) || !s.risk) return false
  const x = measure(s, s.mark.price, s.margin)
  return matches(x, s.risk) && x.level === s.risk.level && x.warning.toFixed() === s.risk.warningEquity
}
export function proposal(s, mode, cap, keep) {
  if (!own(guardModes, mode)) throw Error('请选择保护方式')
  if (mode !== 'off' && (!s.mark?.fresh || s.blocked)) throw Error(s.blocked || '请刷新标记价')
  const p = s.policy
  if (mode === 'auto') {
    if (!s.leverage) throw Error('当前仓位仅支持提醒')
    if (!budget(cap) || !budget(keep)) throw Error('上限和保留余额须填 0 至 10 亿，最多 8 位小数')
    if (new D(cap).lte(p.spent)) throw Error('累计上限须高于已追加的 ' + p.spent + ' USDT')
    cap = new D(cap).toFixed()
    keep = new D(keep).toFixed()
  } else cap = keep = '0'
  if (p.mode === mode && p.cap === cap && p.keepFree === keep) throw Error('设置未变化')
  const room = remaining(cap, p.spent),
    funds = D.min(room, D.max(0, new D(s.free).minus(keep)))
  return {
    body: { kind: 'position_guard', contract: s.contract, mode, cap, keepFree: keep, stamp: p.stamp },
    room: room.toFixed(),
    funds: funds.toFixed()
  }
}
export function validAck(r, body, s) {
  return (
    uuid(r?.id) &&
    r.owner === s.owner &&
    r.contract === s.contract &&
    r.mode === body.mode &&
    r.cap === body.cap &&
    r.keepFree === body.keepFree &&
    r.spent === s.policy.spent &&
    seq(r.revision) &&
    new D(r.revision).gt(s.policy.revision) &&
    time(r.createdMs)
  )
}
export function validGuardEvent(r, owner) {
  if (
    !base(r, owner) ||
    !seq(r.seq) ||
    !uuid(r.id) ||
    !uuid(r.authorization) ||
    r.asset !== 'USDT' ||
    !positionOutcome(r) ||
    !time(r.createdMs) ||
    !time(r.markAt) ||
    !positive(r.mark) ||
    !bound(r.triggerBefore) ||
    !bound(r.triggerAfter) ||
    !limits(r) ||
    r.mode === 'off' ||
    typeof r.read !== 'boolean' ||
    ![r.marginBefore, r.marginAfter, r.amount, r.freeBefore, r.freeAfter, r.remaining].every(money)
  )
    return false
  const x = measure(r, r.mark, r.marginBefore)
  if (
    !matches(x, r) ||
    (r.state === 'warning' ? x.level !== 'warning' : x.level !== 'critical') ||
    !remaining(r.cap, r.spent).eq(r.remaining) ||
    !new D(r.freeBefore).minus(r.amount).eq(r.freeAfter) ||
    !new D(r.marginBefore).plus(r.amount).eq(r.marginAfter)
  )
    return false
  if (r.state !== 'added')
    return r.amount === '0' && r.movement === null && r.triggerAfter === r.triggerBefore
  return (
    seq(r.movement) &&
    positive(r.amount) &&
    x.equity.gt(0) &&
    x.equity.plus(r.amount).gt(x.maintenance) &&
    r.createdMs >= r.markAt &&
    r.createdMs - r.markAt <= 90000 &&
    new D(r.freeAfter).gte(r.keepFree) &&
    new D(r.spent).gte(r.amount) &&
    new D(r.spent).lte(r.cap)
  )
}
function positionOutcome(r) {
  return (
    own(guardStates, r.state) &&
    (r.state === 'warning' || (r.state === 'alert' ? r.mode === 'alert' : r.mode === 'auto'))
  )
}
export function validPage(
  r,
  owner,
  { settings = false, active = false, unread = false, reference = '' } = {}
) {
  if (
    !owner ||
    r?.owner !== owner ||
    r.scope !== 'mine' ||
    !Array.isArray(r.items) ||
    r.items.length > 20 ||
    typeof r.unread !== 'boolean' ||
    !(r.next === null || (seq(r.next) && r.next === r.items.at(-1)?.seq))
  )
    return false
  return r.items.every((x, i) => {
    if (!seq(x?.seq) || (i && !new D(r.items[i - 1].seq).gt(x.seq))) return false
    if (!settings)
      return (!reference || reference === x.id) && (!unread || x.read === false) && validGuardEvent(x, owner)
    return (
      base(x, owner) &&
      uuid(x.id) &&
      limits(x) &&
      time(x.createdMs) &&
      typeof x.active === 'boolean' &&
      budget(x.usedAtChange) &&
      new D(x.usedAtChange).lte(x.spent) &&
      (x.revokedMs === null || time(x.revokedMs)) &&
      (!active || x.active) &&
      (!x.active || (x.mode !== 'off' && !x.revokedMs && x.lotState === 'open'))
    )
  })
}
