import Decimal from 'decimal.js'
import { symbols, stepFor, uid } from './twap.js'

// A tick price is at most 12 digits. Exact integer powers up to the 32nd
// grid are kept in decimal form, including in WebViews without BigInt.
const D = Decimal.clone({ precision: 420 })
export const states = {
  active: '运行中',
  stopped: '已停止',
  protected: '保护停止',
  failed: '补单受阻',
  completed: '已完成',
  expired: '已到期'
}
export const method = { arithmetic: '等差', geometric: '等比' }
export const orderState = {
  filled: '已成交',
  open: '挂单中',
  cancelled: '已撤销',
  expired_in_match: '自成交保护',
  expired: '已结束'
}
export const amount = (v) => typeof v === 'string' && /^(0|[1-9]\d{0,23})(\.\d{1,8})?$/.test(v)
const positive = (v) => amount(v) && new D(v).gt(0) && new D(v).lte('1000000000')
const price = (v) => positive(v) && new D(v).dp() <= 2
const count = (v) => Number.isSafeInteger(v) && v >= 0
const time = (v) => count(v) && v > 0 && v < 253400000000000
const serial = (v) => typeof v === 'string' && /^[1-9]\d{0,18}$/.test(v)
const equal = (a, b) =>
  a === b ||
  !!(
    a &&
    b &&
    typeof a === 'object' &&
    typeof b === 'object' &&
    Array.isArray(a) === Array.isArray(b) &&
    Object.keys(a).length === Object.keys(b).length &&
    Object.keys(a).every((k) => Object.hasOwn(b, k) && equal(a[k], b[k]))
  )
export const canonical = (v) => (/^(?:\d{1,10}(?:\.\d{0,8})?|\.\d{1,8})$/.test(v) ? new D(v).toFixed() : '')
const ticks = (low, high, i, n, geometric) => {
  if (i === 0) return low
  if (i === n) return high
  if (!geometric) return low + Math.floor(((high - low) * i) / n)
  const target = new D(low).pow(n - i).times(new D(high).pow(i))
  let l = low,
    h = high
  while (h - l > 1) {
    const m = Math.floor((h + l) / 2)
    if (new D(m).pow(n).lte(target)) l = m
    else h = m
  }
  return l
}
function scope(s) {
  return (
    s &&
    symbols.includes(s.symbol) &&
    Object.hasOwn(method, s.spacing) &&
    price(s.lower) &&
    price(s.upper) &&
    positive(s.quantity) &&
    count(s.grids) &&
    s.grids >= 2 &&
    s.grids <= 32 &&
    count(s.rounds) &&
    s.rounds >= 1 &&
    s.rounds <= 100 &&
    count(s.seconds) &&
    (s.seconds === 30 || (s.seconds >= 300 && s.seconds <= 2592000)) &&
    (s.stop === null || price(s.stop)) &&
    (s.take === null || price(s.take))
  )
}
export function calculate(s, mark, fees) {
  if (!scope(s)) throw Error('请输入区间、每格数量、2 至 32 格和 1 至 100 轮')
  if (
    !positive(mark) ||
    !fees ||
    typeof fees.revision !== 'string' ||
    !/^(0|[1-9]\d{0,18})$/.test(fees.revision) ||
    ![fees.makerPpm, fees.takerPpm].every((v) => count(v) && v < 1000000)
  )
    throw Error('请刷新参考价与费率')
  const q = new D(s.quantity),
    step = stepFor('spot', s.symbol),
    m = new D(mark)
  if (!q.mod(step).isZero()) throw Error('每格数量须为 ' + step + ' 的整数倍')
  const low = new D(s.lower).times(100).toNumber(),
    high = new D(s.upper).times(100).toNumber(),
    n = s.grids
  if (high - low < n) throw Error('请扩大价格区间或减少格数')
  if ((s.stop && new D(s.stop).gte(D.min(s.lower, m))) || (s.take && new D(s.take).lte(D.max(s.upper, m))))
    throw Error('停止价应在区间外，下界低于现价，上界高于现价')
  const fee = new D(Math.max(fees.makerPpm, fees.takerPpm)).div(1000000)
  const buy = q.div(step).div(new D(1).minus(fee)).ceil().times(step)
  if (buy.gt('1000000000')) throw Error('买入量超出范围')
  const pts = []
  let pivot = 0
  for (let i = 0; i <= n; i++) {
    const px = new D(ticks(low, high, i, n, s.spacing === 'geometric')).div(100)
    if (i && px.lte(pts[i - 1])) throw Error('等比价格取整后重复，请扩大区间')
    pts.push(px)
    if (px.minus(m).abs().lt(pts[pivot].minus(m).abs())) pivot = i
  }
  let quote = new D(0)
  const cells = []
  for (let i = 0; i < n; i++) {
    const cost = buy.times(pts[i]),
      sale = q.times(pts[i + 1])
    if (D.max(cost, sale).gt('1000000000')) throw Error('单格成交额超出上限')
    if (D.min(cost, sale).lt(5)) throw Error('每笔委托至少 5 USDT，请提高每格数量')
    const spread = sale.minus(sale.times(fee).toDP(8, D.ROUND_DOWN)).minus(cost)
    if (spread.lte(0)) throw Error('扣费及取整后不足以买回，请增加每格数量或扩大间距')
    if (i < pivot) quote = quote.plus(cost)
    cells.push({
      cell: i + 1,
      bid: pts[i].toFixed(),
      ask: pts[i + 1].toFixed(),
      first: i < pivot ? 'buy' : 'sell',
      spread: spread.toFixed()
    })
  }
  const base = q.times(n - pivot)
  if (D.max(quote, base).gt('1000000000')) throw Error('首批金额超出范围')
  return {
    pivot,
    cells,
    step,
    buyQty: buy.toFixed(),
    sellQty: q.toFixed(),
    quote: quote.toFixed(),
    base: base.toFixed()
  }
}
function validTerms(t, owner) {
  try {
    return (
      uid(t?.id) &&
      !!owner &&
      t.owner === owner &&
      time(t.previewMs) &&
      time(t.observedMs) &&
      t.previewMs >= t.observedMs &&
      t.previewMs - t.observedMs <= 90000 &&
      t.expiresMs === t.previewMs + 60000 &&
      equal(t.layout, calculate(t.spec, t.mark, t.fees))
    )
  } catch {
    return false
  }
}
const signature = (v) => typeof v === 'string' && /^[a-f0-9]{64}$/.test(v)
export function validQuote(r, owner, s) {
  return (
    validTerms(r?.terms, owner) &&
    signature(r.stamp) &&
    time(r.serverMs) &&
    r.terms.previewMs <= r.serverMs &&
    r.serverMs < r.terms.expiresMs &&
    equal(s, r.terms.spec)
  )
}
export const quoteBody = (q) => ({ kind: 'spot_grid', terms: q.terms, stamp: q.stamp })
export function validPending(p, owner) {
  if (!owner || p?.owner !== owner || !/^[-A-Za-z0-9_:.]{12,96}$/.test(p.nonce) || typeof p.key !== 'string')
    return false
  const b = p.body
  return b?.kind === 'spot_grid'
    ? validTerms(b.terms, owner) && signature(b.stamp)
    : b?.kind === 'grid_stop' && uid(b.id)
}
export function validReply(r, p) {
  if (
    !validPending(p, p?.owner) ||
    r?.owner !== p.owner ||
    r.kind !== 'spot_grid' ||
    !time(r.atMs) ||
    !symbols.includes(r.symbol) ||
    !count(r.count) ||
    r.count > 32
  )
    return false
  const b = p.body
  return b.kind === 'spot_grid'
    ? r.action === 'create' &&
        r.id === b.terms.id &&
        r.count === b.terms.spec.grids &&
        r.symbol === b.terms.spec.symbol
    : r.action === 'stop' && r.id === b.id
}
function validPlan(p, owner) {
  return (
    uid(p?.id) &&
    p.owner === owner &&
    serial(p.seq) &&
    scope(p.spec) &&
    Object.hasOwn(states, p.state) &&
    time(p.createdMs) &&
    p.expiresMs === p.createdMs + p.spec.seconds * 1000 &&
    (p.state === 'active' ? p.endedMs === null : time(p.endedMs) && p.endedMs >= p.createdMs) &&
    count(p.cancelled) &&
    count(p.open) &&
    p.open <= p.spec.grids &&
    count(p.orders) &&
    p.orders >= p.spec.grids &&
    p.orders <= 2 * p.spec.grids * p.spec.rounds &&
    count(p.completed) &&
    p.completed <= p.spec.grids * p.spec.rounds &&
    amount(p.heldQuote) &&
    amount(p.heldBase) &&
    typeof p.reason === 'string'
  )
}
const current = (p, u) =>
  p?.owner === u &&
  p.scope === 'mine' &&
  time(p.serverMs) &&
  Array.isArray(p.items) &&
  p.items.length <= 20 &&
  (p.next === null || (serial(p.next) && p.next === p.items.at(-1)?.seq))
export function validList(r, owner, active) {
  return (
    current(r, owner) &&
    r.items.every((p) => validPlan(p, owner) && (p.state === 'active') === active) &&
    new Set(r.items.map((p) => p.id)).size === r.items.length
  )
}
const signed = (v) => typeof v === 'string' && amount(v.replace(/^-/, ''))
function validLeg(e, t) {
  if (
    !uid(e?.order) ||
    !count(e.cell) ||
    !count(e.leg) ||
    e.leg < 1 ||
    e.leg > t.spec.rounds * 2 ||
    !Object.hasOwn(orderState, e.state)
  )
    return false
  const c = t.layout.cells[e.cell - 1]
  if (!c || c.cell !== e.cell) return false
  const buy = (c.first === 'buy') === (e.leg % 2 === 1)
  return (
    e.side === (buy ? 'buy' : 'sell') &&
    e.price === (buy ? c.bid : c.ask) &&
    e.quantity === (buy ? t.layout.buyQty : t.layout.sellQty) &&
    amount(e.prevented)
  )
}
export function validDetail(r, owner, id) {
  const p = r?.plan,
    t = p?.terms
  if (
    !current(r, owner) ||
    !validPlan(p, owner) ||
    p.id !== id ||
    !validTerms(t, owner) ||
    t.id !== id ||
    !equal(p.spec, t.spec)
  )
    return false
  if (
    !Array.isArray(p.heads) ||
    p.heads.length !== p.spec.grids ||
    !p.heads.every(
      (h, i) =>
        h.cell === i + 1 &&
        validLeg(h, t) &&
        amount(h.remaining) &&
        new D(h.remaining).plus(h.prevented).lte(h.quantity)
    )
  )
    return false
  const live = p.heads.filter((h) => h.state === 'open')
  const buy = live
    .filter((h) => h.side === 'buy')
    .reduce((v, h) => v.plus(new D(h.price).times(h.remaining)), new D(0))
  const sell = live.filter((h) => h.side === 'sell').reduce((v, h) => v.plus(h.remaining), new D(0))
  if (
    live.length !== p.open ||
    !buy.eq(p.heldQuote) ||
    !sell.eq(p.heldBase) ||
    p.heads.reduce((a, h) => a + h.leg, 0) !== p.orders
  )
    return false
  return (
    ['net', 'paired'].every((key) => {
      const x = p.totals?.[key]
      return signed(x?.quote) && signed(x.base) && amount(x.bnbFee)
    }) &&
    r.items.every(
      (e) =>
        validLeg(e, t) &&
        serial(e.seq) &&
        time(e.atMs) &&
        amount(e.cash) &&
        amount(e.filled) &&
        amount(e.fee) &&
        amount(e.bnbFee) &&
        new D(e.filled).plus(e.prevented).lte(e.quantity)
    )
  )
}
