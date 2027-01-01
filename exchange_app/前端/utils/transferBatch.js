import Decimal from 'decimal.js'
import { transferChecker, transferWallets, transferCoins } from '../../shared/security/transfer-batch.js'
import { transferAssets } from './venueMarkets.js'
const D = Decimal.clone({ precision: 50 })
export const checks = transferChecker((a, b, changes) => changes.reduce((n, x) => n.plus(x), new D(a)).eq(b))
export function normalizeAmount(x) {
  const s = String(x).trim()
  if (!/^(?:\d{1,10}(?:\.\d{0,8})?|\.\d{1,8})$/.test(s)) return ''
  const d = new D(s)
  return d.gt(0) && d.lte('1000000000') ? d.toFixed() : ''
}
export function available(wallets, items, from, asset, except = -1) {
  const free = wallets.find((p) => p.wallet === from && p.asset === asset)?.free || '0'
  const n = items.reduce(
    (n, r, i) =>
      i !== except && r.from === from && r.asset === asset ? n.minus(normalizeAmount(r.amount) || 0) : n,
    new D(free)
  )
  return D.max(0, n).toFixed()
}
export function instruction(wallets, rows) {
  if (!rows.length || rows.length > 12) throw Error('一次最多 12 笔')
  const items = []
  for (const [index, row] of rows.entries()) {
    const n = '第 ' + (index + 1) + ' 笔'
    const { from, to, asset } = row
    if (
      !transferWallets.includes(from) ||
      !transferWallets.includes(to) ||
      from === to ||
      !transferCoins.includes(asset) ||
      !transferAssets(from, to).includes(asset)
    )
      throw Error(n + ' 的划转方向或币种不支持')
    const amount = normalizeAmount(row.amount)
    if (!amount) throw Error(n + ' 请填写正数，最多 8 位小数')
    for (const r of items.filter((s) => s.asset === asset)) {
      if (r.from === from && r.to === to) throw Error(n + ' 与前面方向和币种相同，请合并数量')
      if (r.to === from || r.from === to) throw Error(n + ' 同币种不能在同一账户同时划入和划出')
    }
    if (new D(amount).gt(available(wallets, items, from, asset)))
      throw Error(n + ' 超过该账户可划出的 ' + asset + ' 合计')
    items.push({ from, to, asset, amount })
  }
  return { items }
}
export function collect(wallets, from, to) {
  return transferAssets(from, to)
    .map((asset) => ({ from, to, asset, amount: available(wallets, [], from, asset) }))
    .filter((r) => r.amount !== '0')
}
