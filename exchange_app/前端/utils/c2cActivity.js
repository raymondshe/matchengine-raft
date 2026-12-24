const sequence = (x) =>
  typeof x === 'string' && /^(0|[1-9]\d{0,18})$/.test(x) && (x.length < 19 || x <= '9223372036854775807')
const orderId = (x) => typeof x === 'string' && /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(x)
export const compareRevision = (a, b) => a.length - b.length || (a > b ? 1 : a < b ? -1 : 0)
export const validActivityRevision = sequence
export const orderActivity = (feed, id) => feed?.orders?.[id] || feed?.floor || '0'
export function currentTakerSlots(snapshot, activity) {
  if (activity?.takerSlots && sequence(activity.revision)
      && compareRevision(activity.revision, snapshot?.takerSlotRevision || '0') >= 0)
    return activity.takerSlots
  return snapshot?.takerSlots
}
export function mergeActivity(previous, packet, revision, incremental = false) {
  if (
    !packet ||
    !sequence(revision) ||
    packet.revision !== revision ||
    !Number.isSafeInteger(packet.unreadChats) ||
    packet.unreadChats < 0
  )
    throw Error('订单消息与账户版本不一致')
  if (previous?.revision === revision) return previous
  const next = { revision, unreadChats: packet.unreadChats, floor: revision, orders: {} }
  if (packet.takerSlots !== undefined) {
    const slots=packet.takerSlots
    if (!slots || slots.limit!==2 || !Number.isSafeInteger(slots.used) || slots.used<0 ||
        slots.remaining!==Math.max(0,slots.limit-slots.used)) throw Error('主动下单名额需重新核对')
    next.takerSlots=slots
  }
  if (!incremental || packet.changed === null) return next
  if (
    !Array.isArray(packet.changed) ||
    packet.changed.length > 64 ||
    !packet.changed.every(
      (r) => r && orderId(r.id) && sequence(r.revision) && compareRevision(r.revision, revision) <= 0
    )
  )
    throw Error('订单活动需重新核对')
  const orders = { ...previous?.orders }
  for (const item of packet.changed) orders[item.id] = item.revision
  const sorted = Object.entries(orders).sort((a, b) => compareRevision(b[1], a[1]))
  const oldFloor = previous?.floor || '0',
    evicted = sorted[128]?.[1] || '0'
  next.floor = compareRevision(oldFloor, evicted) > 0 ? oldFloor : evicted
  next.orders = Object.fromEntries(sorted.slice(0, 128).filter(([, r]) => compareRevision(r, next.floor) > 0))
  return next
}
export function validInbox(r, owner, scope) {
  return (
    !!r &&
    r.owner === owner &&
    r.scope === scope &&
    sequence(r.summary?.revision) &&
    Number.isSafeInteger(r.summary.unreadChats) &&
    r.summary.unreadChats >= 0 &&
    Array.isArray(r.items) &&
    r.items.every(
      (o) =>
        orderId(o.id) &&
        sequence(o.revision) &&
        ['buyer', 'seller'].includes(o.role) &&
        ['order', 'chat', 'cancel', 'review'].includes(o.kind) &&
        ['pending', 'paid', 'disputed', 'filled', 'expired', 'cancelled', 'refunded'].includes(o.state) &&
        typeof o.peer === 'string' &&
        typeof o.unread === 'boolean' &&
        Number.isSafeInteger(o.atMs) &&
        [o.quantity, o.fiat].every((v) => typeof v === 'string' && /^\d+(\.\d{1,8})?$/.test(v)) &&
        (o.lastMessage === null ||
          (sequence(o.lastMessage?.seq) &&
            typeof o.lastMessage.mine === 'boolean' &&
            typeof o.lastMessage.preview === 'string'))
    )
  )
}
// Take the conservative side of the network round trip. A fixed handset clock
// offset never enters the calculation, and old replies cannot extend a window.
export function observePayment(packet, start, end) {
  if (
    !Number.isSafeInteger(packet?.serverTime) ||
    packet.serverTime <= 0 ||
    !sequence(packet.activityRevision) ||
    !Number.isFinite(start) ||
    !Number.isFinite(end) ||
    end < start
  )
    return null
  return { server: packet.serverTime, start, revision: packet.activityRevision }
}
export function paymentWindow(o, sample, elapsed, required = '0') {
  const cutoff = Math.min(Number(o?.deadline) * 1000, o?.cancel_due ?? Infinity)
  if (
    !o ||
    !sample ||
    !Number.isFinite(elapsed) ||
    elapsed < sample.start ||
    !Number.isSafeInteger(cutoff) ||
    cutoff <= 0
  )
    return { verified: false, payable: false, expired: false, remaining: 0 }
  const age = elapsed - sample.start,
    now = sample.server + age,
    remaining = Math.max(0, cutoff - now)
  const verified = age < 15000 && compareRevision(sample.revision, required) >= 0
  return {
    verified,
    payable: verified && o.state === 'pending' && remaining > 0,
    expired: o.state === 'pending' && remaining === 0,
    remaining,
    now,
    cancelOpen: verified && Number.isSafeInteger(o.cancel_due) && now < o.cancel_due
  }
}
export function countdown(ms) {
  const sec = Math.max(0, Math.ceil(ms / 1000))
  return Math.floor(sec / 60) + ':' + String(sec % 60).padStart(2, '0')
}
