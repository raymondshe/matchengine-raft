import Decimal from 'decimal.js'
import { coins, accountNames } from '../../data/coins.js'

Decimal.set({ precision: 36 })
export const D = (value) => new Decimal(value)
export const round = (value) => D(value).toDecimalPlaces(12, Decimal.ROUND_DOWN).toNumber()
export const spotFee = D('0.001')
export const year = 365 * 86400000

export function requireThat(condition, message) {
  if (!condition) throw new Error(message)
}

export function amount(value, label = '数量', places = 8) {
  const raw =
    typeof value === 'number' && Number.isFinite(value) ? D(value).toFixed() : String(value ?? '').trim()
  requireThat(/^\d+(?:\.\d+)?$/.test(raw) && raw.length <= 30, '请填写有效的' + label)
  const n = D(raw)
  requireThat(n.gt(0) && n.lte('1000000000000') && n.dp() <= places, label + '超出允许范围或精度')
  return n
}

export function credit(book, account, asset, delta) {
  requireThat(
    Object.prototype.hasOwnProperty.call(accountNames, account) &&
      Object.prototype.hasOwnProperty.call(coins, asset),
    '账户或币种无效'
  )
  const balances = book.wallets[account]
  const next = D(balances[asset] || 0).plus(delta)
  requireThat(next.gte(0), asset + ' 可用余额不足')
  balances[asset] = round(next)
}

export function id(book, prefix) {
  return prefix + '-' + (++book.sequence).toString(36).toUpperCase().padStart(6, '0')
}

export function flow(book, type, account, asset, value, detail, now) {
  book.flows.unshift({ id: id(book, 'TX'), type, account, asset, amount: round(value), detail, at: now })
}
