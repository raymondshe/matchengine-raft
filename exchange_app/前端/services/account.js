import { computed, shallowRef } from 'vue'
import { newAccount, positionPnl, interest, marginDebt } from './ledger.js'
import { prices, quotes, futures } from './market.js'
import { toast } from '../utils/format.js'

const key = 'exchange.pro.local-account.v1'
export const account = shallowRef(newAccount())
let chain = Promise.resolve()

function read() {
  const value = uni.getStorageSync(key)
  if (!value) return newAccount()
  if (value.version !== 1 || !value.wallets) throw new Error('本机账户数据版本不兼容')
  return { ...newAccount(), ...value }
}
export function syncAccount() {
  try {
    account.value = read()
  } catch (err) {
    toast(err.message || '读取本机账户失败')
  }
}

export function transact(edit) {
  const change = () => {
    const copy = JSON.parse(JSON.stringify(read()))
    const result = edit(copy)
    if (result !== false) {
      uni.setStorageSync(key, copy)
      account.value = copy
    }
    return result
  }
  const run = () =>
    typeof navigator !== 'undefined' && navigator.locks ? navigator.locks.request(key, change) : change()
  const result = chain.then(run)
  chain = result.catch(() => {})
  return result
}

export async function action(edit, message) {
  try {
    const result = await transact(edit)
    if (message) toast(typeof message === 'function' ? message(result) : message)
    return true
  } catch (err) {
    toast(err.message || '无法保存本机账户')
    return false
  }
}
export const toggleHidden = () =>
  action((a) => {
    a.hidden = !a.hidden
  })
export const toggleFavorite = (symbol) =>
  action(
    (a) => {
      const saved = a.favorites.includes(symbol)
      a.favorites = saved ? a.favorites.filter((x) => x !== symbol) : [...a.favorites, symbol]
      return !saved
    },
    (added) => (added ? '已加入自选' : '已移出自选')
  )

export const holdings = computed(() => {
  const book = account.value
  const list = {}
  const add = (wallet, asset, free = 0, held = 0, debt = 0) => {
    const rowKey = wallet + '.' + asset
    const row = list[rowKey] || { wallet, asset, free: 0, held: 0, debt: 0 }
    row.free += free
    row.held += held
    row.debt += debt
    row.total = row.free + row.held - row.debt
    row.value = row.total * (prices.value[asset] || 0)
    list[rowKey] = row
  }
  for (const [wallet, balances] of Object.entries(book.wallets))
    for (const [asset, n] of Object.entries(balances)) add(wallet, asset, n)
  for (const o of book.orders)
    if (o.status === 'open') add(o.market === 'spot' ? 'spot' : 'futures', o.reserveAsset, 0, o.reserved)
  for (const p of book.positions)
    add(
      'futures',
      'USDT',
      0,
      Math.max(0, p.margin + positionPnl(p, futures.value[p.symbol]?.price || p.entry))
    )
  for (const plan of book.savings) add('earn', plan.asset, 0, plan.quantity + interest(plan))
  for (const p of book.strategies)
    if (p.status === 'active' && p.mode === 'limit') add('spot', p.from, 0, p.quantity)
  for (const o of book.p2p)
    if (o.side === 'sell' && ['pending', 'paid'].includes(o.status)) add('funding', 'USDT', 0, o.units)
  for (const m of Object.values(book.margin)) {
    add('margin', 'USDT', m.cash, 0, marginDebt(m))
    add('margin', m.base, m.units)
  }
  return Object.values(list).sort((a, b) => b.value - a.value)
})
export const netValue = computed(() => holdings.value.reduce((sum, row) => sum + row.value, 0))
export const dailyChange = computed(() =>
  holdings.value.reduce((sum, row) => {
    const change = quotes.value[row.asset + 'USDT']?.change || 0
    return change > -100 ? sum + (row.value * change) / (100 + change) : sum
  }, 0)
)
export const portfolioLine = computed(() =>
  Array.from({ length: 43 }, (_, i) =>
    holdings.value.reduce((sum, row) => {
      const series = quotes.value[row.asset + 'USDT']?.spark
      return (
        sum +
        row.total *
          (series?.[Math.round((i * (series.length - 1)) / 42)] ?? prices.value[row.asset] ?? 0)
      )
    }, 0)
  )
)
