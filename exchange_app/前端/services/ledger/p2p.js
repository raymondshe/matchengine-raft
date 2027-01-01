import Decimal from 'decimal.js'
import { D, round, requireThat, amount, credit, flow, id } from './money.js'

export function createP2P(book, { side, fiat, rate, channel, merchant }, now = Date.now()) {
  requireThat(['buy', 'sell'].includes(side), '买卖方向无效')
  const cash = amount(fiat, '模拟法币金额', 2)
  const quote = amount(rate, '模拟单价', 4)
  requireThat(cash.gte(100) && cash.lte(20000), '单笔模拟金额为 100 至 20,000 CNY')
  const units = cash.div(quote).toDecimalPlaces(8, Decimal.ROUND_DOWN).toNumber()
  if (side === 'buy') {
    requireThat(D(book.fiat).gte(cash), '模拟法币余额不足')
    book.fiat = round(D(book.fiat).minus(cash))
  } else credit(book, 'funding', 'USDT', -units)
  const order = {
    id: id(book, 'C2C'),
    side,
    cash: cash.toNumber(),
    rate: quote.toNumber(),
    units,
    channel,
    merchant,
    at: now,
    expires: now + 15 * 60000,
    status: 'pending'
  }
  book.p2p.unshift(order)
  return order
}

export function finishP2P(book, orderId, next, now = Date.now()) {
  const o = book.p2p.find((r) => r.id === orderId)
  requireThat(o && ['pending', 'paid'].includes(o.status), '订单状态已更新')
  if (o.status === 'pending' && now >= o.expires) next = 'expired'
  if (next === 'cancelled' || next === 'expired') {
    requireThat(o.status === 'pending', '付款确认后无法取消')
    if (o.side === 'buy') book.fiat = round(D(book.fiat).plus(o.cash))
    else credit(book, 'funding', 'USDT', o.units)
  } else if (next === 'paid') requireThat(o.status === 'pending', '订单已确认付款')
  else if (next === 'filled') {
    requireThat(o.status === 'paid', '请先完成模拟付款确认')
    if (o.side === 'buy') credit(book, 'funding', 'USDT', o.units)
    else book.fiat = round(D(book.fiat).plus(o.cash))
    flow(
      book,
      o.side === 'buy' ? 'C2C 模拟买入' : 'C2C 模拟卖出',
      'funding',
      'USDT',
      o.side === 'buy' ? o.units : -o.units,
      o.id + ' · ' + o.cash + ' CNY',
      now
    )
  } else throw new Error('未知 C2C 状态')
  o.status = next
  o.updated = now
  return next
}

export function expireP2P(book, now) {
  let changed = false
  for (const o of book.p2p) {
    if (o.status === 'pending' && now >= o.expires) {
      finishP2P(book, o.id, 'expired', now)
      changed = true
    }
  }
  return changed
}
