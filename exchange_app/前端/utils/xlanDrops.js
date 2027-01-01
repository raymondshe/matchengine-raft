import Decimal from 'decimal.js'

const D = Decimal.clone({ precision: 75 })
export const dropCoins = ['USDT', 'BTC', 'ETH', 'BNB', 'SOL']
export const dropHours = { 1: '近 1 小时', 24: '近 1 天', 168: '近 7 天', 720: '近 30 天' }
export const receiptStates = { credited: '已到账', dust: '不足最小单位' }
const money = (n) => typeof n === 'string' && /^(0|[1-9]\d{0,11})(\.\d{1,8})?$/.test(n)
const positive = (n) => money(n) && new D(n).gt(0)
const seq = (n) => typeof n === 'string' && /^[1-9]\d{0,18}$/.test(n)
const weight = (n) => typeof n === 'string' && /^[1-9]\d{0,25}$/.test(n)
const id = (k) => typeof k === 'string' && /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(k)
const int = (n) => Number.isSafeInteger(n) && n >= 0
const duration = (t) => t.endMs - t.startMs
export const dropPeriod = (t) => dropHours[duration(t) / 3600000]
export function averageHeld(x) {
  const d = new D(x.weight).div(duration(x)).div(100000000).toDP(8, D.ROUND_DOWN)
  return d.eq(0) ? '< 0.00000001' : d.toFixed()
}
export function sharePercent(x) {
  const part = new D(x.weight).times(100).div(x.totalWeight).toDP(6, D.ROUND_DOWN)
  return part.eq(0) ? '< 0.000001%' : part.toFixed() + '%'
}
export function holdingTime(ms) {
  const h = Math.floor(ms / 3600000),
    m = Math.floor(ms / 60000) % 60
  const s = ((ms % 60000) / 1000).toFixed(3).replace(/\.?0+$/, '')
  return (h ? h + ' 小时 ' : '') + (m ? m + ' 分 ' : '') + (s || '0') + ' 秒'
}
function terms(t) {
  return (
    t &&
    dropCoins.includes(t.asset) &&
    positive(t.budget) &&
    new D(t.budget).lte(1e9) &&
    positive(t.cap) &&
    new D(t.cap).lte(1e8) &&
    int(t.startMs) &&
    t.startMs > 0 &&
    int(t.endMs) &&
    !!dropPeriod(t) &&
    /^[0-9a-f]{64}$/.test(t.commitment) &&
    weight(t.totalWeight) &&
    new D(t.totalWeight).lte(new D(duration(t)).times('10000000000000000'))
  )
}
export function validDropReceipt(x, owner, reference = '') {
  if (
    !owner ||
    x?.owner !== owner ||
    !id(x.id) ||
    !id(x.campaign) ||
    !seq(x.seq) ||
    !terms(x) ||
    x.wallet !== 'spot' ||
    (reference && x.id !== reference) ||
    !money(x.amount) ||
    !weight(x.weight) ||
    !int(x.createdMs) ||
    x.createdMs < x.endMs ||
    !int(x.changes) ||
    ![x.opening, x.closing].every(money) ||
    !new D(x.weight).lte(x.totalWeight) ||
    new D(x.weight).gt(new D(x.cap).times(duration(x)).times(1e8))
  )
    return false
  const payout = new D(x.weight).times(x.budget).div(x.totalWeight).toDP(8, D.ROUND_DOWN)
  return (
    payout.eq(x.amount) &&
    (payout.gt(0) ? x.state === 'credited' && seq(x.credit) : x.state === 'dust' && x.credit === null)
  )
}
function validRound(x, owner, ref) {
  const t = x?.terms
  if (
    !terms(t) ||
    !id(x.id) ||
    !seq(x.seq) ||
    !seq(t.through) ||
    !int(t.holders) ||
    !int(t.recipients) ||
    t.recipients < 1 ||
    t.recipients > t.holders ||
    !int(x.done) ||
    x.done > t.holders ||
    !int(x.createdMs) ||
    x.createdMs < t.endMs ||
    x.createdMs >= t.endMs + 120000 ||
    ![t.planned, t.largest].every(positive) ||
    !money(t.refund) ||
    !money(x.paid) ||
    !new D(t.refund).plus(t.planned).eq(t.budget) ||
    new D(x.paid).gt(t.planned) ||
    new D(t.largest).gt(t.planned)
  )
    return false
  if (x.state === 'completed') {
    if (!int(x.completedMs) || x.completedMs < x.createdMs || x.done !== t.holders || x.paid !== t.planned)
      return false
  } else if (x.state !== 'paying' || x.completedMs !== null || x.done >= t.holders) return false
  if (!x.mine) return x.mine === null && !ref
  const m = x.mine
  return (
    validDropReceipt(m, owner, ref) &&
    m.campaign === x.id &&
    m.createdMs >= x.createdMs &&
    (!x.completedMs || m.createdMs <= x.completedMs) &&
    ['startMs', 'endMs', 'cap', 'budget', 'totalWeight', 'asset', 'commitment'].every((k) => m[k] === t[k])
  )
}
export function validDropPage(r, owner, { asset = '', mine = false, reference = '' } = {}) {
  if (
    !owner ||
    r?.owner !== owner ||
    r.scope !== 'mine' ||
    !Array.isArray(r.items) ||
    r.items.length > 20 ||
    new Set(r.items.map((x) => x?.id)).size !== r.items.length ||
    !(r.next === null || (r.items.length === 20 && seq(r.next) && r.next === r.items.at(-1).seq))
  )
    return false
  if (!mine && (!money(r.available) || !int(r.serverMs))) return false
  return r.items.every(
    (x, i) =>
      (mine ? validDropReceipt(x, owner, reference) : validRound(x, owner, reference)) &&
      (!asset || asset === (mine ? x.asset : x.terms.asset)) &&
      (!i || new D(x.seq).lt(r.items[i - 1].seq))
  )
}
// Verify every time slice and the final integral, even across page boundaries.
export function verifySpans(r, entry, offset = 0, through = entry.startMs, sum = '0') {
  if (
    !r ||
    r.owner !== entry.owner ||
    r.id !== entry.id ||
    r.offset !== offset ||
    !int(r.count) ||
    !Array.isArray(r.items) ||
    !r.items.length ||
    r.items.length > 20 ||
    r.weight !== entry.weight ||
    r.count < offset + r.items.length ||
    r.next !== (r.count === offset + r.items.length ? null : offset + r.items.length)
  )
    throw Error('持币明细与回执不一致')
  let used = new D(sum)
  for (const x of r.items) {
    if (
      !x ||
      !id(x.source) ||
      !positive(x.balance) ||
      !positive(x.eligible) ||
      !int(x.startMs) ||
      !int(x.endMs) ||
      x.startMs < through ||
      x.endMs <= x.startMs ||
      x.endMs > entry.endMs ||
      !weight(x.weight) ||
      !D.min(x.balance, entry.cap).eq(x.eligible) ||
      !new D(x.eligible).times(1e8).times(duration(x)).eq(x.weight)
    )
      throw Error('持币数量或区间不一致')
    through = x.endMs
    used = used.plus(x.weight)
  }
  if (used.gt(entry.weight) || (r.next === null) !== used.eq(entry.weight))
    throw Error('持币时间与合计权重不符')
  return { through, sum: used.toFixed(), next: r.next }
}
