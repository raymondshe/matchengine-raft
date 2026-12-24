import Decimal from 'decimal.js'
import { venueSymbols, quantityStep } from './venueMarkets.js'
import { feeEstimate, validFeeRates } from './tradeFees.js'

const D = Decimal.clone({ precision: 65 })
const trunc = (x) => x.toDecimalPlaces(8, D.ROUND_DOWN)
const up = (x) => x.toDecimalPlaces(8, D.ROUND_CEIL)
const decimal = (v) =>
  typeof v === 'string' && /^-?(0|[1-9]\d{0,32})(?:\.\d{0,7}[1-9])?$/.test(v) && v !== '-0'
const money = (v) => decimal(v) && !v.startsWith('-')
const positive = (v) => money(v) && v !== '0'
const tick = (v) => positive(v) && new D(v).lte(1e9) && new D(v).mod('0.01').isZero()
const same = (a, b) =>
  a && b && Object.keys(a).length === Object.keys(b).length && Object.keys(a).every((k) => a[k] === b[k])
const hold = (cash, lev) => up(new D(cash).div(lev))
const pct = (net, margin) => (margin === '0' ? null : trunc(new D(net).mul(100).div(margin)).toFixed())
export const leverages = [1, 2, 3, 5, 10]

export function openExposure(body, price, feeBuffer) {
  if (
    body?.venue !== 'perp' ||
    body.intent === 'close' ||
    !leverages.includes(body.leverage) ||
    !money(feeBuffer)
  )
    return null
  const p = calcInput(price),
    q = calcInput(body.quantity)
  if (!p || !q || p === '0' || q === '0') return null
  const notional = trunc(new D(p).times(q))
  const margin = hold(notional, body.leverage)
  return { notional: notional.toFixed(), initial: margin.toFixed(), total: margin.plus(feeBuffer).toFixed() }
}

export function calcInput(s, n = 8) {
  const v = String(s ?? '').trim()
  if (!/^(?:\d{1,10}(?:\.\d{0,8})?|\.\d{1,8})$/.test(v)) return ''
  const x = new D(v)
  return x.lte('1000000000') && x.dp() <= n ? x.toFixed() : ''
}
export function markTick(p) {
  return positive(p) ? new D(p).toDecimalPlaces(2, D.ROUND_HALF_UP).toFixed() : ''
}
export const roiText = (x) => (decimal(x) ? new D(x).toDecimalPlaces(4, D.ROUND_DOWN).toFixed() + '%' : '—')

// Invert the server's integer reserve independently. For n lots a wallet
// must cover ceil(n * unit / leverage) plus n rounded-up fee buffers.
function capacity(free, leverage, unit, buffer, step) {
  const lots = D.min(
    new D(free).times(leverage).dividedToIntegerBy(unit.plus(buffer.times(leverage))),
    new D(1e9).dividedToIntegerBy(step),
    new D('92233720368.54775807').dividedToIntegerBy(unit)
  )
  return lots.times(unit).lt(5) ? '0' : lots.times(step).toFixed()
}

function valid(r, s, owner) {
  if (
    !owner ||
    r?.owner !== owner ||
    !same(r.request, s) ||
    !venueSymbols.perp.includes(s.symbol) ||
    !validFeeRates(r.feeSchedule) ||
    !['long', 'short'].includes(r.positionSide) ||
    !Number.isSafeInteger(r.serverMs) ||
    r.serverMs <= 0 ||
    !tick(r.exit) ||
    ![r.free, r.hold, r.feeBuffer, r.openFee, r.exitFee, r.exitFeeDue, r.initialMargin].every(money) ||
    ![r.quantity, r.entry, r.notional, r.exitNotional].every(positive) ||
    ![r.raw, r.gross, r.net].every(decimal) ||
    ![r.paired, r.liquidation, r.warning].every((x) => x === null || positive(x)) ||
    !(r.breakEven === null || tick(r.breakEven)) ||
    typeof r.ownAtExit !== 'boolean' ||
    typeof r.pairedAtExit !== 'boolean'
  )
    return false
  const close = !!s.contract,
    long = r.positionSide === 'long'
  const q = new D(r.quantity),
    step = quantityStep('perp', s.symbol)
  if (
    q.gt(1e9) ||
    !q.mod(step).isZero() ||
    !trunc(q.mul(r.entry)).eq(r.notional) ||
    !trunc(q.mul(r.exit)).eq(r.exitNotional) ||
    (s.sizeMode === 'quantity' && !q.eq(s.size))
  )
    return false
  const raw = trunc(q.times(new D(r.exit).minus(r.entry))).mul(long ? 1 : -1)
  const net = new D(r.gross).minus(r.openFee).minus(r.exitFee)
  if (!raw.eq(r.raw) || !net.eq(r.net) || r.roi !== pct(r.net, r.initialMargin)) return false
  const fees = (price, intent) =>
    feeEstimate(r.feeSchedule, { quantity: r.quantity, symbol: s.symbol, venue: 'perp', intent }, price)
  if (fees(r.exit, 'close')[s.exitRole] !== r.exitFeeDue) return false
  if (close) {
    if (
      ![r.closeable, r.positionQuantity].every(positive) ||
      !money(r.positionMargin) ||
      q.gt(r.closeable) ||
      new D(r.closeable).gt(r.positionQuantity) ||
      !trunc(q.mul(r.positionMargin).div(r.positionQuantity)).eq(r.initialMargin) ||
      (s.sizeMode === 'available' && !q.eq(r.closeable)) ||
      r.hold !== '0' ||
      r.openFee !== '0' ||
      r.feeBuffer !== '0' ||
      r.comparison?.length !== 0 ||
      !D.min(r.exitFeeDue, new D(r.free).plus(r.initialMargin).plus(r.gross)).eq(r.exitFee) ||
      new D(r.gross).abs().gt(raw.abs()) ||
      raw.mul(r.gross).lt(0)
    )
      return false
  } else {
    const f = fees(r.entry, 'open')
    if (
      !tick(r.entry) ||
      r.entry !== s.entry ||
      r.leverage !== s.leverage ||
      r.positionSide !== s.side ||
      r.gross !== r.raw ||
      f[s.openRole] !== r.openFee ||
      f.reserve !== r.feeBuffer ||
      r.exitFee !== r.exitFeeDue ||
      new D(r.notional).lt(5) ||
      !hold(r.notional, r.leverage).eq(r.initialMargin) ||
      !new D(r.initialMargin).add(r.feeBuffer).eq(r.hold) ||
      !Array.isArray(r.comparison) ||
      r.comparison.length !== leverages.length ||
      r.paired !== null ||
      r.pairedAtExit
    )
      return false
    const unit = new D(step).mul(r.entry)
    const buffer = up(unit.mul(Math.max(r.feeSchedule.takerPpm, r.feeSchedule.makerPpm)).div(1e6))
    for (const [i, c] of r.comparison.entries()) {
      if (
        c.leverage !== leverages[i] ||
        ![c.margin, c.hold].every(positive) ||
        !money(c.maxQuantity) ||
        c.maxQuantity !== capacity(r.free, c.leverage, unit, buffer, step) ||
        !hold(r.notional, c.leverage).eq(c.margin) ||
        !new D(c.margin).add(f.reserve).eq(c.hold) ||
        pct(r.net, c.margin) !== c.roi ||
        (c.liquidation !== null && !positive(c.liquidation)) ||
        (c.leverage === s.leverage && c.liquidation !== r.liquidation)
      )
        return false
    }
    if (s.sizeMode !== 'quantity') {
      const budget = s.sizeMode === 'available' ? r.free : s.size
      if (new D(r.hold).gt(budget) || r.quantity !== capacity(budget, s.leverage, unit, buffer, step))
        return false
    }
  }
  if (s.targetMode === 'price') {
    if (r.targetNet !== null || r.exit !== s.target) return false
  } else {
    const goal = s.targetMode === 'net' ? new D(s.target) : up(new D(s.target).mul(r.initialMargin).div(100))
    if (!decimal(r.targetNet) || !goal.eq(r.targetNet) || net.lt(goal)) return false
  }
  if (
    r.mark !== null &&
    (!positive(r.mark?.price) || !Number.isSafeInteger(r.mark?.atMs) || typeof r.mark.fresh !== 'boolean')
  )
    return false
  if (r.mark?.fresh) {
    const mark = new D(r.mark.price),
      delta = trunc(mark.div(10))
    if (
      !positive(r.band?.low) ||
      !positive(r.band?.high) ||
      !mark.minus(delta).eq(r.band.low) ||
      !mark.plus(delta).eq(r.band.high) ||
      !decimal(r.atMark?.equity) ||
      !money(r.atMark?.maintenance)
    )
      return false
  } else if (r.band !== null || r.atMark !== null) return false
  if (r.draft === null) return typeof r.unavailable === 'string' && !!r.unavailable
  const price = close ? r.exit : r.entry
  return (
    r.unavailable === null &&
    r.mark?.fresh === true &&
    new D(price).gte(r.band.low) &&
    new D(price).lte(r.band.high) &&
    new D(r.free).gte(r.hold) &&
    same(r.draft, {
      symbol: s.symbol,
      side: long !== close ? 'buy' : 'sell',
      intent: close ? 'close' : 'open',
      contract: s.contract || null,
      price,
      quantity: r.quantity,
      leverage: r.leverage
    })
  )
}
export function validScenario(r, request, owner) {
  try {
    return valid(r, request, owner) === true
  } catch {
    return false
  }
}
// Recalculate on transfer to the ticket. Normal mark updates that keep a valid
// band do not invalidate a fixed-price scenario, but changed fees or lots do.
export function sameDraft(a, b) {
  return !!(
    a?.draft &&
    b?.draft &&
    a.owner === b.owner &&
    same(a.request, b.request) &&
    same(a.draft, b.draft) &&
    same(a.feeSchedule, b.feeSchedule) &&
    [
      'free',
      'hold',
      'initialMargin',
      'net',
      'positionQuantity',
      'positionMargin',
      'closeable',
      'exit',
      'liquidation',
      'paired'
    ].every((k) => a[k] === b[k])
  )
}
