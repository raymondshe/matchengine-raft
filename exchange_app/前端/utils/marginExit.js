import Decimal from 'decimal.js'
import { venueSymbols, quantityStep } from './venueMarkets.js'
const D = Decimal.clone({ precision: 64 })
export const exitModes = { repay: '一键还清', close: '平仓结算', history: '结算记录' }
export const exitBands = { 50: '0.5%', 100: '1%', 300: '3%', 500: '5%', 1000: '10%' }
export const exitStates = { closed: '已平仓', repaid: '已还清' }
const money = (x) => typeof x === 'string' && /^(0|[1-9]\d{0,11})(\.\d{1,8})?$/.test(x)
const positive = (x) => money(x) && new D(x).gt(0)
const serial = (x) => typeof x === 'string' && /^(0|[1-9]\d{0,18})$/.test(x)
const seq = (x) => serial(x) && x !== '0'
const uuid = (x) => typeof x === 'string' && /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(x)
const int = (x) => Number.isSafeInteger(x) && x > 0
const market = (x) =>
  x &&
  venueSymbols.margin.includes(x.symbol) &&
  typeof x.sweep === 'boolean' &&
  (x.mode === 'repay' ? x.settle === '' : x.mode === 'close' && [x.symbol, 'USDT'].includes(x.settle))
const match = (x, y) => ['symbol', 'mode', 'settle', 'sweep'].every((k) => x[k] === y[k])
const asset = (x, i) => (i ? x.symbol : 'USDT')
const two = (rows) => Array.isArray(rows) && rows.length === 2
function validOrder(x, symbol) {
  if (
    !x ||
    !['buy', 'sell'].includes(x.side) ||
    ![x.quantity, x.price, x.cash].every(positive) ||
    !money(x.fee) ||
    !serial(x.revision) ||
    !Number.isSafeInteger(x.rate) ||
    x.rate < 0 ||
    x.rate > 1000000
  )
    return false
  const q = new D(x.quantity),
    p = new D(x.price),
    cash = new D(x.cash),
    buy = x.side === 'buy'
  if (!q.mod(quantityStep('spot', symbol)).eq(0) || !p.mod('0.01').eq(0) || q.mul(p).lt(5)) return false
  if (buy ? cash.gt(q.mul(p)) : cash.lt(q.mul(p))) return false
  return (buy ? q : cash).mul(x.rate).div(1e6).toDP(8, D.ROUND_DOWN).eq(x.fee)
}
function withinReview(t, cash) {
  const x = t.trade
  if (!positive(x.mark) || !Number.isSafeInteger(t.request.bandBps)) return false
  const amount = new D(cash)
  const nominal = new D(x.mark).mul(x.quantity)
  if (amount.minus(nominal).abs().mul(10000).gt(nominal.mul(t.request.bandBps))) return false
  if (x.side === 'buy' && t.request.mode === 'close' && t.request.settle === t.request.symbol) {
    const left = new D(t.legs[0].free).minus(t.legs[0].ceiling).minus(amount)
    const lot = new D(x.price).mul(quantityStep('spot', t.request.symbol))
    if (left.lt(0) || left.gte(D.max(5, lot))) return false
  }
  return true
}
export function exitAmount(t, i, cap = false) {
  const l = t.legs[i],
    x = t.trade
  const due = cap ? new D(l.ceiling) : new D(l.principal).add(l.interest)
  let free = new D(l.free).minus(due)
  if (x) {
    const incoming = (x.side === 'buy') === (i === 1),
      qty = i ? x.quantity : x.cash
    free = incoming ? free.add(qty).minus(x.fee) : free.minus(qty)
  }
  return { due: due.toFixed(), left: free.toFixed() }
}
export function validExitQuote(q, owner, request) {
  const t = q?.terms,
    r = t?.request
  if (
    !owner ||
    !request ||
    !market(r) ||
    t.owner !== owner ||
    !uuid(t.id) ||
    !match(r, request) ||
    !Number.isSafeInteger(r.bandBps) ||
    r.bandBps !== request.bandBps ||
    !Object.prototype.hasOwnProperty.call(exitBands, r.bandBps) ||
    typeof q.stamp !== 'string' ||
    !/^[0-9a-f]{64}$/.test(q.stamp) ||
    !int(t.quotedMs) ||
    !int(t.expiresMs) ||
    !int(q.serverMs) ||
    t.quotedMs > q.serverMs ||
    t.expiresMs <= q.serverMs ||
    t.expiresMs - t.quotedMs !== 45000 ||
    !serial(t.loanTip) ||
    typeof t.bnb?.enabled !== 'boolean' ||
    !['off', 'earn', 'auto'].includes(t.xlan?.mode) ||
    !two(t.legs) ||
    !t.legs.every(
      (l, i) =>
        l &&
        l.asset === asset(r, i) &&
        [l.free, l.principal, l.interest, l.ceiling].every(money) &&
        serial(l.tip) &&
        new D(l.principal).add(l.interest).lte(l.ceiling)
    )
  )
    return false
  const x = t.trade
  if (x !== null) {
    if (
      !validOrder(x, r.symbol) ||
      !positive(x.mark) ||
      !positive(x.best) ||
      !int(x.observedMs) ||
      !int(x.levels)
    )
      return false
    const p = new D(x.price),
      best = new D(x.best),
      mark = new D(x.mark)
    if ([best, p].some((price) => price.minus(mark).abs().mul(10000).gt(mark.mul(r.bandBps)))) return false
    if (x.side === 'buy' ? best.gt(p) : best.lt(p)) return false
    if (!best.mod('0.01').eq(0) || !withinReview(t, x.cash)) return false
    const bestCash = best.mul(x.quantity)
    if (x.side === 'buy' ? bestCash.gt(x.cash) : bestCash.lt(x.cash)) return false
    const incoming = x.side === 'buy' ? 1 : 0
    const short = new D(t.legs[incoming].free).lt(exitAmount(t, incoming).due)
    if (!short && (r.mode === 'repay' || r.settle !== asset(r, incoming))) return false
    if ([0, 1].some((i) => new D(exitAmount(t, i, true).left).lt(0))) return false
  }
  return (
    [0, 1].every((i) => new D(exitAmount(t, i).left).gte(0)) &&
    (r.mode === 'close' || t.legs.some((l) => positive(l.principal) || positive(l.interest)))
  )
}
export function validExitReceipt(x, owner, t = null) {
  if (!owner || x?.owner !== owner || !market(x) || !uuid(x.id) || !int(x.createdMs) || !two(x.legs))
    return false
  if (
    t &&
    (t.owner !== owner ||
      x.id !== t.id ||
      !match(x, t.request) ||
      x.createdMs < t.quotedMs ||
      x.createdMs >= t.expiresMs ||
      !!x.trade !== !!t.trade)
  )
    return false
  const y = x.trade
  if (y !== null) {
    if (
      !validOrder(y, x.symbol) ||
      !uuid(y.order) ||
      !seq(y.first) ||
      !seq(y.last) ||
      !int(y.fills) ||
      new D(y.last).minus(y.first).lt(y.fills - 1) ||
      y.feeAsset !== (y.side === 'buy' ? x.symbol : 'USDT')
    )
      return false
    if (
      t &&
      (!['side', 'quantity', 'price', 'rate', 'revision'].every((k) => y[k] === t.trade[k]) ||
        !withinReview(t, y.cash) ||
        (y.side === 'buy' ? new D(y.cash).gt(t.trade.cash) : new D(y.cash).lt(t.trade.cash)))
    )
      return false
  }
  return (
    x.legs.every((l, i) => {
      if (
        !l ||
        l.asset !== asset(x, i) ||
        ![l.opening, l.principal, l.interest, l.paid, l.remaining, l.transferred].every(money) ||
        !serial(l.tip) ||
        !new D(l.principal).add(l.interest).eq(l.paid) ||
        (positive(l.paid) ? !uuid(l.repayment) : l.repayment !== null)
      )
        return false
      if (positive(l.transferred)) {
        if (!x.sweep || !seq(l.credit) || !seq(l.debit) || l.debit !== l.tip || new D(l.credit).lte(l.debit))
          return false
      } else if (l.credit !== null || l.debit !== null) return false
      if (x.sweep && l.remaining !== '0') return false
      if (
        t &&
        (l.opening !== t.legs[i].free ||
          l.principal !== t.legs[i].principal ||
          new D(l.interest).lt(t.legs[i].interest) ||
          new D(l.paid).gt(t.legs[i].ceiling))
      )
        return false
      let net = new D(l.opening).minus(l.paid)
      if (y) {
        const qty = i ? y.quantity : y.cash
        net = (y.side === 'buy') === (i === 1) ? net.plus(qty).minus(y.fee) : net.minus(qty)
      }
      return net.eq(new D(l.remaining).add(l.transferred))
    }) &&
    (!!y || x.legs.some((l) => positive(l.paid) || positive(l.transferred)))
  )
}
export function validExitPage(r, owner, symbol = '', reference = '') {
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
  return r.items.every(
    (x, i) =>
      validExitReceipt(x, owner) &&
      seq(x.seq) &&
      (!symbol || x.symbol === symbol) &&
      (!reference || [x.id, x.trade?.order, ...x.legs.map((l) => l.repayment)].includes(reference)) &&
      (!i || new D(x.seq).lt(r.items[i - 1].seq))
  )
}
