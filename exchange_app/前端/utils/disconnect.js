import Decimal from 'decimal.js'
const Amount = Decimal.clone({ precision: 60 })
export const windows = [15, 30, 60, 120, 300]
export const guardStates = {
  armed: '保护中',
  stopped: '主动关闭',
  fired: '超时已撤单',
  finished: '委托已结束'
}
export const guardSides = { buy: '买入', sell: '卖出' }
export const guardMarkets = { all: '全部账户', spot: '现货', margin: '逐仓', futures: '永续' }
export const guardSymbols = ['ETH', 'BTC', 'BNB', 'SOL']
export const guardId = (x) => typeof x === 'string' && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(x)
const integer = (x) => Number.isSafeInteger(x) && x >= 0
const clock = (x) => integer(x) && x > 0
const money = (x) => typeof x === 'string' && /^(0|[1-9]\d{0,11})(\.\d{1,8})?$/.test(x)
const pos = (x) => money(x) && new Amount(x).gt(0)
export const account = (o) => (o.wallet === 'spot' ? '现货' : o.wallet === 'futures' ? '永续' : '逐仓')
export function validOrder(o) {
  return (
    guardId(o?.id) &&
    guardSymbols.includes(o.symbol) &&
    ['buy', 'sell'].includes(o.side) &&
    (o.market === 'spot'
      ? ['spot', 'margin:' + o.symbol].includes(o.wallet)
      : o.market === 'perp' && o.wallet === 'futures') &&
    o.asset === (o.side === 'buy' || o.market === 'perp' ? 'USDT' : o.symbol) &&
    [o.price, o.remaining, o.quantity].every(pos) &&
    [o.iceberg, o.filled, o.reserved, o.repayCap].every(money) &&
    new Amount(o.remaining).plus(o.filled).lte(o.quantity) &&
    new Amount(o.repayCap).lte(o.reserved) &&
    (o.goodTillMs === null || (o.wallet === 'futures' && clock(o.goodTillMs))) &&
    typeof o.revision === 'string' &&
    /^(0|[1-9]\d{0,18})$/.test(o.revision)
  )
}
export function validOrders(items) {
  return (
    Array.isArray(items) &&
    items.length <= 32 &&
    items.every(validOrder) &&
    new Set(items.map((x) => x.id)).size === items.length
  )
}
export function validPreview(p, owner, seconds, rows) {
  const t = p?.terms
  return (
    guardId(t?.id) &&
    t.owner === owner &&
    windows.includes(seconds) &&
    t.seconds === seconds &&
    clock(t.atMs) &&
    t.expiresMs === t.atMs + 60000 &&
    typeof p.stamp === 'string' &&
    /^[0-9a-f]{64}$/.test(p.stamp) &&
    validOrders(t.orders) &&
    validOrders(rows) &&
    rows.length > 0 &&
    rows.length === t.orders.length &&
    rows.every((o) => {
      const r = t.orders.find((x) => x.id === o.id)
      return !!r && Object.keys(o).every((k) => r[k] === o[k])
    })
  )
}
export function validGuard(g, owner, full = false) {
  if (
    !owner ||
    g?.owner !== owner ||
    !guardId(g.id) ||
    !windows.includes(g.seconds) ||
    !integer(g.beat) ||
    !clock(g.startMs) ||
    !clock(g.lastMs) ||
    g.lastMs < g.startMs ||
    g.deadlineMs !== g.lastMs + g.seconds * 1000 ||
    !Object.prototype.hasOwnProperty.call(guardStates, g.state) ||
    !integer(g.size) ||
    g.size < 1 ||
    g.size > 32 ||
    !integer(g.cancelled) ||
    g.cancelled > g.size ||
    (g.state === 'fired') !== g.cancelled > 0 ||
    (g.state === 'armed' ? g.endMs !== null : !clock(g.endMs) || g.endMs < g.lastMs) ||
    (g.state === 'fired' && g.endMs < g.deadlineMs) ||
    (g.state === 'stopped' && g.endMs >= g.deadlineMs)
  )
    return false
  if (!full) return true
  return (
    validOrders(g.orders) &&
    g.orders.length === g.size &&
    typeof g.renewable === 'boolean' &&
    g.orders.filter((o) => o.result?.applied).length === g.cancelled &&
    g.orders.every((o) => {
      const r = o.result
      return (
        r &&
        typeof r.state === 'string' &&
        typeof r.applied === 'boolean' &&
        [r.remaining, r.filled, r.released, r.repaid].every(money) &&
        new Amount(r.remaining).lte(o.remaining) &&
        new Amount(r.filled).gte(o.filled) &&
        new Amount(r.filled).plus(r.remaining).lte(o.quantity) &&
        new Amount(r.released).lte(o.reserved) &&
        new Amount(r.repaid).lte(r.released) &&
        new Amount(r.repaid).lte(o.repayCap) &&
        (r.applied ? r.state === 'cancelled' && pos(r.remaining) : r.released === '0') &&
        (r.released === '0'
          ? r.movement === null
          : typeof r.movement === 'string' && /^[1-9]\d*$/.test(r.movement)) &&
        (r.repaid === '0' ? r.repayment === null : typeof r.repayment === 'string' && r.repayment.length > 0)
      )
    })
  )
}
export function lockedTotals(orders) {
  const map = {}
  for (const o of orders) {
    const item = map[o.asset] ?? { asset: o.asset, held: '0', repay: '0' }
    for (const [key, v] of [
      ['held', o.result?.released ?? o.reserved],
      ['repay', o.result?.repaid ?? o.repayCap]
    ])
      item[key] = new Amount(item[key]).plus(v).toFixed()
    map[o.asset] = item
  }
  return Object.values(map).filter((r) => r.held !== '0')
}
export function remainingSeconds(seconds, deadline, observed) {
  if (!windows.includes(seconds) || !clock(deadline) || !clock(observed)) return 0
  return Math.min(seconds, Math.max(0, Math.ceil((deadline - observed) / 1000)))
}
export function validBeat(j, r) {
  return (
    !!j &&
    !!r &&
    r.owner === j.owner &&
    r.id === j.id &&
    r.beat === j.beat + 1 &&
    r.seconds === j.seconds &&
    clock(r.serverMs) &&
    clock(r.deadlineMs) &&
    r.deadlineMs > j.deadlineMs &&
    r.deadlineMs > r.serverMs &&
    r.deadlineMs <= r.serverMs + j.seconds * 1000 &&
    r.deadlineMs - j.seconds * 1000 < j.deadlineMs
  )
}
