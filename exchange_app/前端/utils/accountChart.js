import Decimal from 'decimal.js'
import { readTradeActivity } from './tradeActivity.js'

const Quantity = Decimal.clone({ precision: 80 })
export const samePrice = (a, b) => new Quantity(a).eq(b)
export const countAccountTrades = (rows) =>
  rows.reduce((n, m) => n.plus(m.buy?.trades || 0).plus(m.sell?.trades || 0), new Quantity(0)).toFixed()
export function accountSide(side, intent, account) {
  if (account !== 'futures') return side === 'buy' ? '买入' : '卖出'
  if (intent === 'close') return side === 'buy' ? '平空' : '平多'
  return side === 'buy' ? '开多' : '开空'
}

export function workingLevels(orders) {
  const levels = new Map()
  for (const order of orders) {
    if (
      order.state !== 'open' ||
      !['buy', 'sell'].includes(order.side) ||
      !/^\d+(\.\d+)?$/.test(order.remaining) ||
      !/^\d+(\.\d+)?$/.test(order.price)
    )
      continue
    const remaining = new Quantity(order.remaining),
      price = new Quantity(order.price)
    if (!remaining.gt(0) || !price.gt(0)) continue
    const key = order.side + '/' + price.toFixed()
    const previous = levels.get(key)
    levels.set(key, {
      side: order.side,
      price: price.toFixed(),
      remaining: remaining.plus(previous?.remaining || 0).toFixed(),
      orders: (previous?.orders || 0) + 1
    })
  }
  return [...levels.values()].sort((a, b) => new Quantity(b.price).cmp(a.price))
}

// Read each response only in the context of the exact request that produced it.
export function accountMarkerPage(result, query, previous) {
  const invalid = () => new Error('个人成交数据与图表不匹配')
  if (
    !result ||
    ['symbol', 'source', 'interval', 'account'].some((k) => result[k] !== query[k]) ||
    typeof result.revision !== 'string' ||
    !/^\d+$/.test(result.revision) ||
    !/^[0-9a-f]{64}$/.test(result.tag)
  )
    throw invalid()
  if (result.unchanged === true) {
    if (!previous || result.tag !== previous.tag || result.revision !== previous.revision) throw invalid()
    return previous
  }
  if (!Array.isArray(result.markers)) throw invalid()
  const requested = new Set(query.times)
  const markers = result.markers.map((row) => {
    if (!row || !requested.delete(row.time)) throw invalid()
    const mark = { time: row.time }
    for (const side of ['buy', 'sell']) {
      if (!(side in row)) continue
      const value = readTradeActivity(row[side])
      if (!value || new Quantity(value.trades).isZero()) throw invalid()
      mark[side] = value
    }
    if (!mark.buy && !mark.sell) throw invalid()
    return mark
  })
  return { tag: result.tag, revision: result.revision, markers }
}
