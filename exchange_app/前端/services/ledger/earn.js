import { rates } from '../../data/coins.js'
import { D, round, year, requireThat, amount, credit, flow, id } from './money.js'

export function subscribeEarn(book, asset, quantity, now = Date.now()) {
  const n = amount(quantity)
  requireThat(Object.prototype.hasOwnProperty.call(rates, asset), '暂不支持该模拟产品')
  credit(book, 'spot', asset, n.neg())
  book.savings.unshift({ id: id(book, 'E'), asset, quantity: n.toNumber(), rate: rates[asset], at: now })
  flow(book, '赚币申购', 'spot', asset, n.neg(), '模拟活期', now)
}

export function interest(plan, now = Date.now()) {
  return round(
    D(plan.quantity)
      .mul(plan.rate)
      .mul(Math.max(0, now - plan.at))
      .div(year)
  )
}

export function redeemEarn(book, planId, now = Date.now()) {
  const index = book.savings.findIndex((p) => p.id === planId)
  requireThat(index >= 0, '此持仓已赎回')
  const p = book.savings[index]
  const total = D(p.quantity).plus(interest(p, now))
  credit(book, 'spot', p.asset, total)
  book.savings.splice(index, 1)
  flow(book, '赚币赎回', 'spot', p.asset, total, '本金及模拟收益', now)
}
