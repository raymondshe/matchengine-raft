import Decimal from 'decimal.js'
import { mergeActivity } from './c2cActivity.js'
import { validOrderFill } from './tradeActivity.js'

import {validNoticeSummary} from './noticeState.js'
const privateDimensions = ['c2c', 'risk', 'notices']
const dimensions = ['orders', 'movements', 'fills']
const sequence = (v) =>
  typeof v === 'string' && /^(0|[1-9]\d{0,18})$/.test(v) && (v.length < 19 || v <= '9223372036854775807')
const cmp = (a, b) => a.length - b.length || (a > b ? 1 : a < b ? -1 : 0)
const key = (r) => r.stream_seq
const money = (v) => typeof v === 'string' && /^\d+(\.\d{1,8})?$/.test(v)
const signedMoney = (v) => typeof v === 'string' && /^-?\d+(\.\d{1,8})?$/.test(v)
const tag = (v) => typeof v === 'string' && v.length > 0 && v.length < 100
const side = (r) => r && tag(r.wallet) && tag(r.symbol) && ['buy', 'sell'].includes(r.side)
const state = (r) =>
  side(r) &&
  ['open', 'filled', 'cancelled', 'expired', 'expired_in_match'].includes(r.state) &&
  [r.quantity, r.remaining, r.price, r.stp_prevented].every(money)
const report = (r) => state(r) && tag(r.order) && sequence(r.revision) && r.revision !== '0'
const execution = (r) => side(r) && tag(r.order) && validOrderFill(r)
const pocket = (r) => r && tag(r.wallet) && tag(r.asset) && money(r.free) && money(r.held)
const recentLimit = 24

export const validAccountCursor = (c) =>
  !!c && dimensions.every((k) => sequence(c[k])) && privateDimensions.every(k => c[k] === undefined || sequence(c[k]))
export const cursorAtMost = (a, b) =>
  validAccountCursor(a) &&
  validAccountCursor(b) &&
  dimensions.every((k) => cmp(a[k], b[k]) <= 0) &&
  privateDimensions.every(k => (a[k] === undefined && b[k] === undefined) ||
    (a[k] !== undefined && b[k] !== undefined && cmp(a[k], b[k]) <= 0))
export const sameAccountCursor = (a, b) =>
  validAccountCursor(a) && validAccountCursor(b) && dimensions.every((k) => a[k] === b[k]) && privateDimensions.every(k=>a[k]===b[k])
function check(condition) {
  if (!condition) throw Error('账户更新需要重新同步')
}
function array(v, max, valid) {
  return Array.isArray(v) && v.length <= max && v.every(valid)
}
function mergeRows(before, after, id, sortKey) {
  const merged = new Map(before.map((row) => [id(row), row]))
  for (const row of after) merged.set(id(row), row)
  return [...merged.values()].sort((a, b) => cmp(sortKey(b), sortKey(a)) || id(a).localeCompare(id(b)))
}
export function accountSnapshot(current, incoming, atRequestStart) {
  if (!incoming.accountStream) return incoming
  const feed = incoming.accountStream
  check(
    feed.owner === incoming.user?.id &&
      validAccountCursor(feed.cursor) &&
      array(feed.executions, recentLimit, (r) => execution(r) && cmp(r.seq, feed.cursor.fills) <= 0) &&
      (feed.latestOrder === null ||
        (report(feed.latestOrder) && cmp(feed.latestOrder.revision, feed.cursor.orders) <= 0))
  )
  if (feed.cursor.notices !== undefined) check(validNoticeSummary(feed.notices,feed.cursor.notices))
  else check(feed.notices===undefined)
  if (feed.cursor.risk !== undefined) check(typeof incoming.marginCallUnread === 'boolean' &&
    (incoming.positionGuardUnread===undefined || typeof incoming.positionGuardUnread==='boolean'))
  const prior = current?.accountStream
  if (feed.cursor.c2c !== undefined) {
    const priorActivity = prior?.owner === feed.owner ? prior.c2cActivity : null
    incoming = {
      ...incoming,
      accountStream: { ...feed, c2cActivity: mergeActivity(priorActivity, feed.c2cActivity, feed.cursor.c2c) }
    }
  }
  if (current === atRequestStart || prior?.owner !== feed.owner || cursorAtMost(prior.cursor, feed.cursor))
    return incoming
  // A socket patch committed while HTTP was in flight. Keep its completed private data and
  // take the rest (support, payment methods, limits, etc.) from the verified HTTP snapshot.
  check(cursorAtMost(feed.cursor, prior.cursor))
  return {
    ...incoming,
    orders: current.orders,
    movements: current.movements,
    wallets: current.wallets,
    chartVersions: current.chartVersions,
    positionSummary: current.positionSummary,
    ...(prior.cursor.risk !== feed.cursor.risk ? {marginCallUnread:current.marginCallUnread,positionGuardUnread:current.positionGuardUnread} : {}),
    ...(prior.cursor.c2c !== feed.cursor.c2c
      ? {
          releaseAttention: current.releaseAttention,
          appealAttention: current.appealAttention,
          cancellation: current.cancellation
        }
      : {}),
    accountStream: prior
  }
}
export function accountUpdate(current, msg) {
  const view = current?.accountStream,
    from = msg?.from,
    to = msg?.cursor
  check(
    view &&
      msg.event === 'update' &&
      view.owner === current.user.id &&
      msg.owner === view.owner &&
      cursorAtMost(from, to) &&
      !sameAccountCursor(from, to)
  )
  if (cursorAtMost(to, view.cursor)) return current
  check(cursorAtMost(from, view.cursor) && cursorAtMost(view.cursor, to))
  const next = { ...current },
    feed = { ...view, cursor: to }
  if (to.notices!==undefined && (from.notices!==to.notices || from.fills!==to.fills || from.movements!==to.movements)) {
    check(validNoticeSummary(msg.notices,to.notices))
    check(['funds','trades'].every(id=>cmp(view.notices[id].revision,msg.notices[id].revision)<=0))
    feed.notices=msg.notices
  }
  if (from.risk !== to.risk) {
    check(typeof msg.marginCallUnread === 'boolean')
    next.marginCallUnread = msg.marginCallUnread
    if (msg.positionGuardUnread!==undefined || current.positionGuardUnread!==undefined) {
      check(typeof msg.positionGuardUnread==='boolean')
      next.positionGuardUnread=msg.positionGuardUnread
    }
  }
  if (from.c2c !== to.c2c) {
    const activity = msg.c2cActivity
    check(
      typeof activity?.releaseAttention === 'boolean' &&
        typeof activity.appealAttention === 'boolean' &&
        activity.cancellation?.owner === view.owner
    )
    feed.c2cActivity = mergeActivity(view.c2cActivity, activity, to.c2c, true)
    next.releaseAttention = activity.releaseAttention
    next.appealAttention = activity.appealAttention
    next.cancellation = activity.cancellation
  }
  if (dimensions.every((k) => from[k] === to[k])) return { ...next, accountStream: feed }
  if (from.orders !== to.orders) {
    check(
      array(msg.orderReports, 256, report) &&
        new Decimal(to.orders).minus(from.orders).eq(msg.orderReports.length) &&
        msg.orderReports[0].revision === to.orders &&
        array(msg.orders, 256, (r) => state(r) && r.uid === view.owner && tag(r.id) && sequence(key(r)))
    )
    const ids = new Set(msg.orders.map((r) => r.id))
    check(
      msg.orderReports.every(
        (r, i, rows) =>
          ids.has(r.order) &&
          cmp(r.revision, from.orders) > 0 &&
          (!i || cmp(r.revision, rows[i - 1].revision) < 0)
      )
    )
    next.orders = mergeRows(current.orders, msg.orders, (r) => r.id, key).filter(
      (r, i) => r.state === 'open' || i < 150
    )
    feed.latestOrder = msg.orderReports[0]
  }
  if (from.movements !== to.movements) {
    check(
      array(msg.wallets, 256, pocket) &&
        array(
          msg.movements,
          100,
          (r) =>
            r &&
            r.uid === view.owner &&
            sequence(key(r)) &&
            tag(r.wallet) &&
            tag(r.asset) &&
            money(r.free_after) &&
            money(r.held_after) &&
            signedMoney(r.free_delta) &&
            signedMoney(r.held_delta)
        ) &&
        msg.movements[0]?.stream_seq === to.movements
    )
    next.wallets = msg.wallets
    next.movements = mergeRows(current.movements, msg.movements, key, key).slice(0, 100)
  }
  if (from.fills !== to.fills) {
    check(
      array(
        msg.executions,
        128,
        (r) => execution(r) && cmp(r.seq, from.fills) > 0 && cmp(r.seq, to.fills) <= 0
      ) && msg.executions[0]?.seq === to.fills
    )
    feed.executions = mergeRows(
      feed.executions,
      msg.executions,
      (r) => r.seq + '/' + r.order,
      (r) => r.seq
    ).slice(0, recentLimit)
  }
  check(
    Array.isArray(msg.chartVersions) &&
      msg.chartVersions.every((r) => tag(r.wallet) && tag(r.symbol) && sequence(r.revision)) &&
      msg.positionSummary &&
      typeof msg.positionSummary === 'object'
  )
  return {
    ...next,
    chartVersions: msg.chartVersions,
    positionSummary: msg.positionSummary,
    accountStream: feed
  }
}
