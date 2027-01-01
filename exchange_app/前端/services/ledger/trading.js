import Decimal from 'decimal.js'
import { D, round, spotFee, requireThat, amount, credit, id, flow } from './money.js'

const futuresFee = D('0.0004')

function canFill(order, price) {
  if (order.type === 'market') return true
  if (order.type === 'stop' && !order.triggered) {
    order.triggered = order.side === 'buy' ? price.gte(order.stop) : price.lte(order.stop)
    if (!order.triggered) return false
  }
  return order.side === 'buy' ? price.lte(order.limit) : price.gte(order.limit)
}

function fillSpot(book, order, price, now) {
  const quantity = D(order.quantity)
  const total = quantity.mul(price)
  const buy = order.side === 'buy'
  const asset = buy ? order.base : order.quote
  const received = buy ? quantity : total
  const fee = received.mul(spotFee)
  if (buy) credit(book, 'spot', order.quote, D(order.reserved).minus(round(total)))
  credit(book, 'spot', asset, received.minus(fee))
  Object.assign(order, {
    status: 'filled',
    fillPrice: price.toNumber(),
    reserved: 0,
    fee: round(fee),
    feeAsset: asset,
    filledAt: now
  })
  flow(
    book,
    buy ? '现货买入' : '现货卖出',
    'spot',
    asset,
    received.minus(fee),
    order.symbol + ' · ' + order.id,
    now
  )
}

export function placeSpot(book, pair, input, now = Date.now()) {
  const { side, type } = input
  requireThat(
    ['buy', 'sell'].includes(side) && ['market', 'limit', 'stop'].includes(type),
    '委托参数无效'
  )
  const price = amount(pair.price, '行情价格', 12)
  const limit = type === 'market' ? price : amount(input.limit, '委托价格', 12)
  const quantity = amount(input.quantity)
  const stop = type === 'stop' ? amount(input.stop, '触发价格', 12).toNumber() : null
  const minimum = pair.quote === 'BTC' ? '0.0001' : '5'
  requireThat(quantity.mul(limit).gte(minimum), '最小模拟委托额为 ' + minimum + ' ' + pair.quote)
  const reserveAsset = side === 'buy' ? pair.quote : pair.base
  const reserved = round(side === 'buy' ? quantity.mul(limit) : quantity)
  credit(book, 'spot', reserveAsset, -reserved)
  const order = {
    id: id(book, 'SP'),
    market: 'spot',
    symbol: pair.symbol,
    base: pair.base,
    quote: pair.quote,
    type,
    side,
    limit: limit.toNumber(),
    stop,
    triggered: false,
    quantity: quantity.toNumber(),
    reserveAsset,
    reserved,
    status: 'open',
    at: now
  }
  book.orders.unshift(order)
  if (canFill(order, price)) fillSpot(book, order, price, now)
  return order
}

function fillFuture(book, order, price, now) {
  const qty = D(order.margin).mul(order.leverage).div(price)
  const fee = D(order.margin).mul(order.leverage).mul(futuresFee)
  book.positions.unshift({
    id: id(book, 'POS'),
    symbol: order.symbol,
    side: order.side,
    margin: order.margin,
    leverage: order.leverage,
    quantity: qty.toNumber(),
    entry: price.toNumber(),
    at: now
  })
  Object.assign(order, {
    status: 'filled',
    reserved: 0,
    fillPrice: price.toNumber(),
    filledAt: now,
    quantity: qty.toNumber(),
    fee: round(fee),
    feeAsset: 'USDT'
  })
  flow(
    book,
    '合约开仓',
    'futures',
    'USDT',
    D(order.margin).plus(fee).neg(),
    order.symbol + ' · 逐仓',
    now
  )
}

export function placeFuture(book, symbol, mark, input, now = Date.now()) {
  const margin = amount(input.margin, '保证金')
  const price = amount(mark, '标记价格', 12)
  const { leverage, type, side } = input
  requireThat(['buy', 'sell'].includes(side) && ['market', 'limit'].includes(type), '合约参数无效')
  requireThat([1, 2, 3, 5, 10, 20].includes(leverage), '杠杆倍数无效')
  requireThat(margin.gte(1), '最低模拟保证金为 1 USDT')
  const limit = type === 'limit' ? amount(input.limit, '委托价格', 12) : price
  const reserved = round(margin.plus(margin.mul(leverage).mul(futuresFee)))
  credit(book, 'futures', 'USDT', -reserved)
  const order = {
    id: id(book, 'UM'),
    market: 'futures',
    symbol,
    side,
    type,
    intent: 'open',
    limit: limit.toNumber(),
    margin: margin.toNumber(),
    leverage,
    quantity: margin.mul(leverage).div(limit).toNumber(),
    reserveAsset: 'USDT',
    reserved,
    status: 'open',
    at: now
  }
  book.orders.unshift(order)
  if (canFill(order, price)) fillFuture(book, order, price, now)
  return order
}

export function positionPnl(position, mark) {
  const notional = D(position.margin).mul(position.leverage)
  return round(
    D(mark)
      .minus(position.entry)
      .mul(notional)
      .div(position.entry)
      .mul(position.side === 'buy' ? 1 : -1)
  )
}

export function closeFuture(book, positionId, mark, now = Date.now(), liquidated = false) {
  const index = book.positions.findIndex((p) => p.id === positionId)
  requireThat(index >= 0, '该仓位已平仓')
  const p = book.positions[index]
  const price = amount(mark, '标记价格', 12)
  const equity = Decimal.max(0, D(p.margin).plus(positionPnl(p, price)))
  const fee = Decimal.min(equity, price.mul(p.quantity).mul(futuresFee))
  const released = equity.minus(fee)
  credit(book, 'futures', 'USDT', released)
  book.positions.splice(index, 1)
  const order = {
    id: id(book, 'UM'),
    market: 'futures',
    symbol: p.symbol,
    side: p.side === 'buy' ? 'sell' : 'buy',
    type: 'market',
    intent: liquidated ? 'liquidate' : 'close',
    status: 'filled',
    quantity: p.quantity,
    leverage: p.leverage,
    fillPrice: price.toNumber(),
    fee: round(fee),
    feeAsset: 'USDT',
    at: now,
    filledAt: now,
    reserved: 0
  }
  book.orders.unshift(order)
  flow(
    book,
    liquidated ? '模拟强平' : '合约平仓',
    'futures',
    'USDT',
    released,
    p.symbol + ' · ' + order.id,
    now
  )
}

export function cancelOrder(book, orderId) {
  const order = book.orders.find((row) => row.id === orderId)
  requireThat(order?.status === 'open', '委托状态已变更')
  credit(book, order.market === 'spot' ? 'spot' : 'futures', order.reserveAsset, order.reserved)
  Object.assign(order, { status: 'cancelled', reserved: 0, cancelledAt: Date.now() })
}

export function settleOrders(book, quotes, marks, now) {
  let changed = false
  for (const order of [...book.orders].reverse()) {
    if (order.status !== 'open') continue
    const raw = (order.market === 'spot' ? quotes : marks)[order.symbol]?.price
    if (!(raw > 0) || (order.market === 'spot' ? quotes : marks)[order.symbol].at < order.at) continue
    const previous = order.triggered
    const price = D(raw)
    if (canFill(order, price)) {
      if (order.market === 'spot') fillSpot(book, order, price, now)
      else fillFuture(book, order, price, now)
      changed = true
    } else if (previous !== order.triggered) changed = true
  }
  for (const p of [...book.positions]) {
    const mark = marks[p.symbol]?.price
    if (
      mark &&
      !(marks[p.symbol].at < p.at) &&
      D(p.margin).plus(positionPnl(p, mark)).lte(D(mark).mul(p.quantity).mul('0.005'))
    ) {
      closeFuture(book, p.id, mark, now, true)
      changed = true
    }
  }
  return changed
}
