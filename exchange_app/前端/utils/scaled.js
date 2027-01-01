import Decimal from 'decimal.js'
import sha256 from 'js-sha256'
import { uid, symbols, markets, stepFor } from './twap.js'
import { amount, canonical, orderState } from './spotGrid.js'
export { canonical, orderState }
export const states = {
  active: '挂单中',
  partial: '部分成交后结束',
  filled: '全部成交',
  closed: '未成交结束'
}
export const allocation = { flat: '均分', ascending: '递增', descending: '递减', random: '随机' }
export const effects = {
  NO_SIDE_EFFECT: '普通',
  MARGIN_BUY: '自动借款',
  AUTO_REPAY: '自动还款',
  AUTO_BORROW_REPAY: '自动借还'
}
const D = Decimal.clone({ precision: 60 })
const units = '100000000'
const nInt = (v) => Number.isSafeInteger(v) && v >= 0
const time = (v) => nInt(v) && v > 0 && v < 253400000000000
const positive = (v) => amount(v) && new D(v).gt(0)
const atom = (v) => new D(v).times(units)
const money = (n) => new D(n).div(units).toFixed()
const seq = (v) => typeof v === 'string' && /^[1-9]\d{0,18}$/.test(v)
const error = (s) => {
  throw Error(s)
}
const same = (a, b) =>
  a === b ||
  (!!a &&
    !!b &&
    typeof a === 'object' &&
    typeof b === 'object' &&
    Array.isArray(a) === Array.isArray(b) &&
    Object.keys(a).length === Object.keys(b).length &&
    Object.keys(a).every((k) => Object.hasOwn(b, k) && same(a[k], b[k])))
export function closeCapacity(position) {
  if (!positive(position?.quantity) || !amount(position.pendingClose) || !amount(position.closeable))
    return false
  return new D(position.pendingClose).plus(position.closeable).eq(position.quantity)
}
export function priceBand(mark, percent) {
  if (!positive(mark)) return null
  const p = new D(mark)
  return {
    lower: p
      .times(100 - percent)
      .div(100)
      .toDecimalPlaces(2, D.ROUND_CEIL)
      .toFixed(),
    upper: p
      .times(100 + percent)
      .div(100)
      .toDecimalPlaces(2, D.ROUND_FLOOR)
      .toFixed()
  }
}
function split(s, seed, all) {
  const n = s.parts,
    dist = s.distribution,
    tri = (n * (n + 1)) / 2
  if (!Object.hasOwn(allocation, dist) || !nInt(n) || n < 2 || n > 20) error('请选择分配方式和 2 至 20 档')
  if (all.lt(n)) error('总量不足以分配到每档')
  if (!nInt(s.variance) || (dist === 'random' ? s.variance < 1 || s.variance > 10 : s.variance !== 0))
    error('随机偏差可选 1% 至 10%')
  const ordered = dist === 'ascending' || dist === 'descending'
  if (ordered && all.lt(tri)) error('数量不足以逐档递增或递减')
  const lots = Array.from({ length: n }, (_, k) =>
    ordered
      ? all
          .times(k + 1)
          .div(tri)
          .floor()
      : all.div(n).floor()
  )
  const remainder = all.minus(D.sum(...lots)).toNumber()
  for (let i = n - remainder; i < n; i++) lots[i] = lots[i].plus(1)
  if (dist === 'descending') lots.reverse()
  if (dist === 'random') {
    const bound = all.div(n).floor().times(s.variance).div(100).floor()
    if (!bound.gt(0)) error('随机分配需要更大的每档数量或偏差')
    for (let i = 0; i < Math.floor(n / 2); i++) {
      const h = new D('0x' + sha256('scaled-lots/' + seed + '/' + i).slice(0, 16))
      const v = h
        .div(2)
        .floor()
        .mod(bound)
        .plus(1)
        .times(h.mod(2).eq(0) ? 1 : -1)
      lots[i] = lots[i].plus(v)
      lots[n - 1 - i] = lots[n - 1 - i].minus(v)
    }
  }
  return lots
}
export function calculate(s, seed, fees) {
  if (
    !s ||
    !symbols.includes(s.symbol) ||
    !Object.hasOwn(markets, s.market) ||
    !['buy', 'sell'].includes(s.side) ||
    !Object.hasOwn(effects, s.effect) ||
    (s.market !== 'margin' && s.effect !== 'NO_SIDE_EFFECT') ||
    typeof s.postOnly !== 'boolean'
  )
    error('请核对市场和方向')
  const perp = s.market === 'futures',
    closing = s.contract !== null
  if (
    (closing && (!uid(s.contract) || !perp)) ||
    (!perp || closing ? s.leverage !== 1 : ![1, 2, 3, 5, 10].includes(s.leverage))
  )
    error('仓位或杠杆倍数无效')
  if (
    ![s.lower, s.upper, s.quantity].every(
      (v) => positive(v) && canonical(v) === v && new D(v).lte('1000000000')
    )
  )
    error('请输入上下限与总数量')
  const lo = new D(s.lower).times(100),
    hi = new D(s.upper).times(100)
  if (!lo.isInteger() || !hi.isInteger() || hi.minus(lo).lt(s.parts - 1))
    error('价格按 0.01 USDT 递增，区间需容纳所有档位')
  const step = stepFor(s.market, s.symbol),
    all = new D(s.quantity).div(step)
  if (!all.isInteger()) error('数量步长为 ' + step + ' ' + s.symbol)
  if (
    !fees ||
    ![fees.makerPpm, fees.takerPpm].every((v) => nInt(v) && v <= 1000000) ||
    !(seq(fees.revision) || fees.revision === '0')
  )
    error('费率版本无效')
  const lots = split(s, seed, all),
    base = atom(step)
  let cash = new D(0),
    need = new D(0)
  const rows = lots.map((count, k) => {
    const p = lo
      .plus(
        hi
          .minus(lo)
          .times(k)
          .div(s.parts - 1)
          .round()
      )
      .div(100)
    const qty = count.times(base),
      cost = qty.times(p).floor()
    if (cost.lt(1) || (!closing && cost.lt(500000000))) error('第 ' + (k + 1) + ' 档不足最小委托额')
    const buffer = base
      .times(p)
      .floor()
      .times(Math.max(fees.makerPpm, fees.takerPpm))
      .div(1000000)
      .ceil()
      .times(count)
    const reserve = closing
      ? qty
      : perp
        ? cost.div(s.leverage).ceil().plus(buffer)
        : s.side === 'buy'
          ? cost
          : qty
    cash = cash.plus(cost)
    need = need.plus(reserve)
    return {
      level: k + 1,
      price: p.toFixed(),
      quantity: money(qty),
      notional: money(cost),
      required: money(reserve)
    }
  })
  if (D.max(cash, need).gt('100000000000000000')) error('分批委托总额超限')
  return {
    rows,
    step,
    total: money(cash),
    average: money(cash.div(s.quantity).round()),
    asset: closing || (!perp && s.side === 'sell') ? s.symbol : 'USDT',
    required: money(need),
    wallet: s.market === 'margin' ? 'margin:' + s.symbol : s.market,
    intent: closing ? 'close' : 'open'
  }
}
function validate(s, id, snap) {
  try {
    if (!uid(id) || !snap) return false
    const computed = calculate(s, id, snap.fees)
    if (
      !same(computed, snap.layout) ||
      ![snap.available, snap.credit, snap.borrow].every(amount) ||
      !nInt(snap.capacity?.available) ||
      snap.capacity.available < s.parts
    )
      return false
    const rule = snap.capacity.rule
    if (
      rule?.scope !== s.market ||
      rule.symbol !== s.symbol ||
      !(rule.revision === '0' || seq(rule.revision))
    )
      return false
    if (
      !new D(snap.borrow).eq(D.max(0, new D(computed.required).minus(snap.available))) ||
      new D(snap.credit).lt(snap.borrow)
    )
      return false
    if (snap.borrow !== '0' && !['MARGIN_BUY', 'AUTO_BORROW_REPAY'].includes(s.effect)) return false
    if (s.market !== 'spot') {
      if (!positive(snap.mark) || !time(snap.observedMs)) return false
      const m = new D(snap.mark)
      if (m.mul('0.9').gt(s.lower) || m.mul('1.1').lt(s.upper)) return false
    }
    if (snap.best !== null && !positive(snap.best)) return false
    const hit =
      snap.best !== null && (s.side === 'buy' ? new D(snap.best).lte(s.upper) : new D(snap.best).gte(s.lower))
    return hit === snap.crosses && !(hit && s.postOnly)
  } catch {
    return false
  }
}
export function validTerms(t, owner) {
  return (
    !!owner &&
    t?.owner === owner &&
    time(t.previewMs) &&
    t.expiresMs === t.previewMs + 60000 &&
    validate(t.spec, t.id, t.snapshot)
  )
}
const signature = (v) => typeof v === 'string' && /^[0-9a-f]{64}$/.test(v)
export function validQuote(r, owner, s) {
  return (
    validTerms(r?.terms, owner) &&
    signature(r.stamp) &&
    r.serverMs === r.terms.previewMs &&
    same(s, r.terms.spec)
  )
}
const validSummary = (p, owner) =>
  uid(p?.id) &&
  p.owner === owner &&
  seq(p.seq) &&
  time(p.createdMs) &&
  Object.hasOwn(states, p.state) &&
  nInt(p.open) &&
  positive(p.limitAverage) &&
  amount(p.filled) &&
  amount(p.resting) &&
  positive(p.spec?.quantity) &&
  symbols.includes(p.spec.symbol) &&
  Object.hasOwn(markets, p.spec.market) &&
  Object.hasOwn(allocation, p.spec.distribution) &&
  p.open <= p.spec.parts &&
  new D(p.filled).plus(p.resting).lte(p.spec.quantity)
export function validList(r, owner, active) {
  return (
    r?.scope === 'mine' &&
    r.owner === owner &&
    Array.isArray(r.items) &&
    r.items.every((p) => validSummary(p, owner) && p.open > 0 === active)
  )
}
const meanPrice = (cash, filled) =>
  filled.gt(0) ? cash.div(filled).toDecimalPlaces(8, D.ROUND_HALF_UP).toFixed() : null
const feeAsset = (v) => v === 'USDT' || symbols.includes(v)
function validFee(f) {
  if (!feeAsset(f?.asset) || !amount(f.paid) || !amount(f.waived)) return false
  const paid = f.paidByAsset
  return (
    paid === undefined ||
    (Array.isArray(paid) &&
      paid.length > 0 &&
      paid[0]?.amount === f.paid &&
      paid[0].asset === f.asset &&
      paid.every((p) => feeAsset(p?.asset) && amount(p.amount)))
  )
}
export function validDetail(r, owner, id) {
  const b = r?.batch
  if (
    r?.scope !== 'mine' ||
    r.owner !== owner ||
    !validSummary(b, owner) ||
    b.id !== id ||
    !validate(b.spec, id, b.snapshot) ||
    b.limitAverage !== b.snapshot.layout.average ||
    b.wallet !== b.snapshot.layout.wallet ||
    (b.cancel !== null &&
      (!time(b.cancel?.atMs) ||
        !positive(b.cancel.quantity) ||
        !nInt(b.cancel.count) ||
        b.cancel.count < 1 ||
        b.cancel.count > b.spec.parts ||
        b.open > 0 ||
        new D(b.cancel.quantity).plus(b.filled).gt(b.spec.quantity))) ||
    !Array.isArray(r.items) ||
    r.items.length !== b.spec.parts ||
    new Set(r.items.map((o) => o?.id)).size !== b.spec.parts
  )
    return false
  let open = 0,
    rest = new D(0),
    filled = new D(0),
    held = new D(0),
    cash = new D(0),
    borrowed = new D(0)
  for (const [i, row] of r.items.entries()) {
    const e = b.snapshot.layout.rows[i]
    if (
      !uid(row?.id) ||
      row.level !== i + 1 ||
      row.price !== e.price ||
      row.quantity !== e.quantity ||
      !Object.hasOwn(orderState, row.state) ||
      ![row.remaining, row.filled, row.held, row.cash, row.borrowed, row.prevented].every(amount) ||
      !validFee(row.commission) ||
      !nInt(row.fills) ||
      (row.fills === 0) !== (row.filled === '0') ||
      (row.fills === 0 && row.cash !== '0') ||
      row.average !== meanPrice(new D(row.cash), new D(row.filled)) ||
      !new D(row.remaining).plus(row.filled).plus(row.prevented).eq(row.quantity)
    )
      return false
    if (row.state === 'open') {
      open++
      rest = rest.plus(row.remaining)
    }
    if (row.average !== null && !positive(row.average)) return false
    filled = filled.plus(row.filled)
    cash = cash.plus(row.cash)
    borrowed = borrowed.plus(row.borrowed)
    held = held.plus(row.held)
  }
  const avg = meanPrice(cash, filled)
  const state = open ? 'active' : filled.eq(b.spec.quantity) ? 'filled' : filled.gt(0) ? 'partial' : 'closed'
  return (
    b.state === state &&
    b.open === open &&
    b.resting === rest.toFixed() &&
    b.filled === filled.toFixed() &&
    b.execution?.cash === cash.toFixed() &&
    b.execution.held === held.toFixed() &&
    b.execution.borrowed === borrowed.toFixed() &&
    b.execution.average === avg &&
    borrowed.lte(b.snapshot.borrow)
  )
}
export const quoteBody = (q) => ({ kind: 'scaled_order', terms: q.terms, stamp: q.stamp })
export function validPending(p, owner) {
  if (!owner || p?.owner !== owner || typeof p.key !== 'string' || !/^[-A-Za-z0-9_:.]{12,96}$/.test(p.nonce))
    return false
  const b = p.body
  return b?.kind === 'scaled_order'
    ? validTerms(b.terms, owner) && signature(b.stamp)
    : b?.kind === 'scaled_cancel' && uid(b.id)
}
export function validReply(r, p) {
  if (
    !validPending(p, p?.owner) ||
    r?.owner !== p.owner ||
    r.kind !== p.body.kind ||
    !time(r.atMs) ||
    !symbols.includes(r.symbol) ||
    !positive(r.quantity) ||
    !nInt(r.count) ||
    r.count < 1 ||
    r.count > 20
  )
    return false
  const q = p.body.terms
  return r.kind === 'scaled_cancel'
    ? r.id === p.body.id
    : r.id === q.id &&
        r.symbol === q.spec.symbol &&
        r.market === q.spec.market &&
        r.count === q.spec.parts &&
        r.quantity === q.spec.quantity
}
