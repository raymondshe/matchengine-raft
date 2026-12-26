import Decimal from 'decimal.js'
import { orderAmount } from './orderTicket.js'
import { quantityStep, venueSymbols, marginSymbol } from './venueMarkets.js'
const Money = Decimal.clone({ precision: 80 })
const amount = (s) => typeof s === 'string' && /^(?:0|[1-9]\d*)(?:\.\d{1,8})?$/.test(s)
const seq = (s) => typeof s === 'string' && /^[1-9]\d*$/.test(s)
const id = (s) => typeof s === 'string' && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(s)
export function reductionPreview(plan, raw) {
  const terms = plan?.reductionTerms
  const wallet = (marginSymbol(plan?.wallet) && marginSymbol(plan.wallet)===plan.symbol) ? 'margin' : plan?.wallet
  if (
    !terms ||
    !['armed', 'working'].includes(terms.state) ||
    terms.state !== plan.state ||
    !['spot', 'margin'].includes(wallet) ||
    !venueSymbols[wallet].includes(plan.symbol) ||
    !['buy', 'sell'].includes(plan.side) ||
    terms.quantity !== plan.quantity ||
    !['quantity', 'remaining', 'filled', 'prevented', 'orderReserve', 'conditionReserve'].every((k) =>
      amount(terms[k])
    ) ||
    !new Money(terms.remaining).plus(terms.filled).plus(terms.prevented).eq(terms.quantity) ||
    plan.asset !== (plan.side === 'buy' ? 'USDT' : plan.symbol)
  )
    throw Error('请重新读取当前条件委托')
  const left = orderAmount(raw, quantityStep('spot', plan.symbol), '新剩余数量')
  const removed = new Money(terms.remaining).minus(left)
  if (removed.lte(0)) throw Error('新剩余数量须小于当前余量')
  const active = terms.state === 'armed' ? [plan.takeProfit, plan.stopLoss].filter(Boolean) : [plan.order]
  const order = plan.order
  if (
    (order?.id || null) !== terms.orderId ||
    (order && (order.state !== 'open' || !amount(order.preventedQuantity))) ||
    !active.length ||
    active.some((l) => !l || !amount(l.reservePrice ?? l.price))
  )
    throw Error('关联委托已经变化')
  const minSize = terms.state === 'armed' ? left : left.plus(terms.filled).plus(order.preventedQuantity)
  if (active.some((l) => minSize.times(l.reservePrice ?? l.price).lt(5)))
    throw Error('减量后每个有效委托须满足 5 USDT 最低金额')
  const hold = (price) => (plan.side === 'buy' ? left.times(price) : left)
  const book = order ? hold(order.price) : new Money(0)
  const reserved = hold(Decimal.max(...active.map((l) => l.reservePrice ?? l.price)))
  const extra = reserved.minus(book),
    orderReleased = new Money(terms.orderReserve).minus(book)
  const conditionReleased = new Money(terms.conditionReserve).minus(extra)
  if (orderReleased.lt(0) || conditionReleased.lt(0) || extra.lt(0))
    throw Error('冻结额发生变化，请重新核对')
  let creditReleased
  if (plan.marginCredit) {
    if (!amount(terms.orderBorrowReserve) || !amount(terms.conditionBorrowReserve) ||
      new Money(terms.orderBorrowReserve).gt(terms.orderReserve) ||
      new Money(terms.conditionBorrowReserve).gt(terms.conditionReserve)) throw Error('请刷新本组冻结借款')
    creditReleased = Money.max(0,new Money(terms.orderBorrowReserve).minus(book))
      .plus(Money.max(0,new Money(terms.conditionBorrowReserve).minus(extra))).toFixed()
  }
  return {
    body: { kind: 'reduce_spot_condition', id: plan.id, remaining: left.toFixed(), expected: { ...terms } },
    quantity: new Money(terms.quantity).minus(removed).toFixed(),
    removed: removed.toFixed(),
    orderReleased: orderReleased.toFixed(),
    conditionReleased: conditionReleased.toFixed(),
    released: orderReleased.plus(conditionReleased).toFixed(),
    reserved: reserved.toFixed(),
    asset: plan.asset,
    ...(creditReleased===undefined ? {} : {creditReleased})
  }
}
export function validReduction(r) {
  if (
    r?.kind !== 'reduce_spot_condition' ||
    ![r.id, r.owner, r.reference].every(id) ||
    !seq(r.revision) ||
    !seq(r.marketSeq) ||
    !['armed', 'working'].includes(r.state) ||
    (r.orderId === null ? r.state === 'working' : !id(r.orderId)) ||
    !(
      r.wallet === 'spot' ? venueSymbols.spot : marginSymbol(r.wallet)===r.symbol ? venueSymbols.margin : []
    ).includes(r.symbol) ||
    !['buy', 'sell'].includes(r.side) ||
    r.asset !== (r.side === 'buy' ? 'USDT' : r.symbol) ||
    !Number.isSafeInteger(r.atMs) ||
    r.atMs <= 0 ||
    !Number.isSafeInteger(r.marketAt) ||
    r.marketAt <= 0 ||
    !amount(r.marketPrice) ||
    !new Money(r.marketPrice).gt(0) ||
    ![
      'oldQuantity',
      'quantity',
      'oldRemaining',
      'remaining',
      'removed',
      'filled',
      'prevented',
      'reserved',
      'released',
      'reserveBefore',
      'orderReleased',
      'conditionReleased'
    ].every((k) => amount(r[k]))
  )
    return false
  if (r.marginReturn != null) {
    const m=r.marginReturn
    if (marginSymbol(r.wallet)!==r.symbol || ![m.creditReleased,m.repaid,m.available].every(amount) ||
      new Money(m.creditReleased).gt(r.released) || new Money(m.repaid).gt(m.creditReleased) ||
      !new Money(m.repaid).plus(m.available).eq(r.released) ||
      (m.repaid==='0' ? m.receipt!==null : !id(m.receipt))) return false
  }
  return (
    ['removed', 'remaining', 'released', 'reserved'].every((k) => new Money(r[k]).gt(0)) &&
    (r.orderId !== null || r.orderReleased === '0') &&
    (r.state !== 'working' || r.conditionReleased === '0') &&
    new Money(r.quantity).plus(r.removed).eq(r.oldQuantity) &&
    new Money(r.remaining).plus(r.removed).eq(r.oldRemaining) &&
    new Money(r.remaining).plus(r.filled).plus(r.prevented).eq(r.quantity) &&
    new Money(r.reserved).plus(r.released).eq(r.reserveBefore) &&
    new Money(r.orderReleased).plus(r.conditionReleased).eq(r.released)
  )
}
export function matchesReduction(r, body) {
  const e = body?.expected
  return (
    !!e &&
    body.kind === 'reduce_spot_condition' &&
    validReduction(r) &&
    (e.orderBorrowReserve===undefined ? r.marginReturn==null : !!r.marginReturn) &&
    amount(e.orderReserve) &&
    amount(e.conditionReserve) &&
    new Money(e.orderReserve).plus(e.conditionReserve).eq(r.reserveBefore) &&
    new Money(r.orderReleased).lte(e.orderReserve) &&
    new Money(r.conditionReleased).lte(e.conditionReserve) &&
    r.id === body.id &&
    r.remaining === body.remaining &&
    r.orderId === e.orderId &&
    r.state === e.state &&
    r.oldRemaining === e.remaining &&
    r.oldQuantity === e.quantity &&
    r.filled === e.filled &&
    r.prevented === e.prevented
  )
}
export function reductionPoint(r) {
  if (!validReduction(r)) return null
  return {
    symbol: r.symbol + 'USDT',
    source: 'venue-spot',
    interval: '1m',
    eventKind: 'reduction',
    eventTime: r.marketAt,
    windowEnd: r.atMs >= r.marketAt ? r.atMs : null,
    openTime: Math.floor(r.marketAt / 60000) * 60000,
    price: r.marketPrice,
    field: 'cursor',
    label: '减量时最近成交'
  }
}
