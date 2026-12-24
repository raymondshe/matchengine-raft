import Decimal from 'decimal.js'
import { quantityStep } from './venueMarkets.js'

const Amount = Decimal.clone({ precision: 64 })
const money = (s) => typeof s === 'string' && /^(0|[1-9]\d{0,11})(\.\d{1,8})?$/.test(s)
const period = (n) => Number.isInteger(n) && n >= 1 && n <= 100
const budget = (q) =>
  new Amount(q.available)
    .plus(q.borrowable)
    .times(q.percent)
    .div(100)
    .toDecimalPlaces(8, Decimal.ROUND_DOWN)
const assetFor = (t) =>
  t.intent === 'close' || (t.venue === 'spot' && t.side === 'sell') ? t.symbol : 'USDT'

export function readBalanceSize(q, t, owner) {
  if (
    !q ||
    q.owner !== owner ||
    !['wallet', 'symbol', 'venue', 'side', 'type', 'unit', 'percent'].every((k) => q[k] === t[k]) ||
    q.contract !== (t.contract === '' ? null : (t.contract ?? null)) ||
    q.asset !== assetFor(t) ||
    !period(q.percent) ||
    !['price', 'input', 'available', 'borrowable', 'limit', 'used', 'borrow', 'step'].every((k) =>
      money(q[k])
    ) ||
    q.step !== quantityStep(q.venue, q.symbol) ||
    !new Amount(q.price).gt(0) ||
    !new Amount(q.price).mod('.01').isZero() ||
    (t.price !== undefined && !new Amount(q.price).eq(t.price)) ||
    typeof q.usable !== 'boolean' ||
    typeof q.notice !== 'string' ||
    typeof q.feeRevision !== 'string' ||
    !/^(0|[1-9]\d{0,18})$/.test(q.feeRevision) ||
    !budget(q).eq(q.limit) ||
    new Amount(q.used).gt(q.limit) ||
    !Amount.max(0, new Amount(q.used).minus(q.available)).eq(q.borrow) ||
    new Amount(q.borrow).gt(q.borrowable) ||
    new Amount(q.input).gt('1000000000') ||
    (q.unit === 'base' && !new Amount(q.input).mod(q.step).isZero()) ||
    (q.usable && (q.input === '0' || q.used === '0' || q.notice !== '')) ||
    (!q.usable && !q.notice)
  )
    throw Error('资金比例试算与当前委托不符')
  return q
}

export function withBalanceLimit(body, q) {
  if (!q) return body
  if (
    !q.usable ||
    (body.quoteOrderQty ?? body.quantity) !== q.input ||
    assetFor(body) !== q.asset ||
    (body.quoteOrderQty === undefined ? 'base' : 'quote') !== q.unit ||
    q.type !== body.type ||
    (body.price !== undefined && !new Amount(q.price).eq(body.price)) ||
    (body.wallet === 'margin' ? 'margin:' + body.symbol : body.wallet) !== q.wallet ||
    body.symbol !== q.symbol ||
    body.side !== q.side ||
    body.venue !== q.venue ||
    (body.contract || null) !== q.contract
  )
    throw Error('委托已变化，请重新选择资金比例')
  if (q.feeRevision !== body.feeRevision) throw Error('交易费率已变化，请重新选择资金比例')
  if (body.maxBorrow && new Amount(body.maxBorrow).gt(q.borrow))
    throw Error('所需借款超过比例试算，请重新选择')
  if (body.maxSellQuantity && new Amount(body.maxSellQuantity).gt(q.used))
    throw Error('所需卖币量已变化，请重新选择')
  return {
    ...body,
    kind: 'balance_order',
    orderKind: body.kind,
    balanceLimit: { percent: q.percent, asset: q.asset, amount: q.limit }
  }
}

export function validBalanceProof(p) {
  if (
    !p ||
    !period(p.percent) ||
    !['USDT', 'BTC', 'ETH', 'BNB', 'SOL'].includes(p.asset) ||
    !['limit', 'used', 'available', 'borrowable', 'borrowed', 'price', 'quantity'].every((k) =>
      money(p[k])
    )
  )
    return false
  if (
    !new Amount(p.quantity).gt(0) ||
    typeof p.feeRevision !== 'string' ||
    !/^(0|[1-9]\d{0,18})$/.test(p.feeRevision)
  )
    return false
  const used = new Amount(p.used)
  return (
    used.gt(0) &&
    used.lte(p.limit) &&
    used.lte(budget(p)) &&
    new Amount(p.price).gt(0) &&
    Amount.max(0, used.minus(p.available)).eq(p.borrowed) &&
    new Amount(p.borrowed).lte(p.borrowable)
  )
}

export function matchesBalanceProof(p, b) {
  return (
    validBalanceProof(p) &&
    p.asset === b.balanceLimit?.asset &&
    p.asset === assetFor(b) &&
    p.percent === b.balanceLimit.percent &&
    p.limit === b.balanceLimit.amount &&
    (!b.maxBorrow || new Amount(p.borrowed).lte(b.maxBorrow)) &&
    (b.quantity === undefined || new Amount(p.quantity).eq(b.quantity)) &&
    (b.intent !== 'close' || p.used === b.quantity) &&
    (!b.price || b.pegPriceType || new Amount(p.price).eq(b.price))
  )
}
