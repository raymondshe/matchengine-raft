import { chartDate, dayBoundary, shiftDay } from './chartTime.js'
import { validOrderRecord } from './orderTicket.js'
import { validOrderFill } from './tradeActivity.js'
import { marginSymbol, venueSymbols } from './venueMarkets.js'

export const historyZone = 'Asia/Shanghai'
export const accountLabels = { spot: '现货', margin: '逐仓杠杆', futures: '合约' }
export const sideLabels = { buy: '买入', sell: '卖出' }
export const roleLabels = { maker: '挂单成交', taker: '吃单成交' }
export const statusLabels = {
  open: '当前挂单', partial: '部分成交仍挂单', has_fill: '有实际成交',
  filled: '已成交', cancelled: '已撤单', expired: '已到期', expired_in_match: '自成交保护到期'
}
export const historySymbols = venueSymbols.spot

export function historyDefaults(wallet, symbol) {
  const account = marginSymbol(wallet) ? 'margin' : Object.keys(accountLabels).includes(wallet) ? wallet : ''
  return { account, symbol: historySymbols.includes(symbol) ? symbol : '', side: '', status: '', role: '',
    startDay: '', endDay: '', order: '' }
}

// Browser history entries can survive a reload or a back navigation. Accept only
// this account's filter choices for the exact page that saved them.
export function restoreTradeView(saved, owner, path) {
  if (!saved || saved.owner !== owner || saved.path !== path || !['orders','executions'].includes(saved.tab)) return null
  const f = saved.filters
  if (!f || !['', ...Object.keys(accountLabels)].includes(f.account) ||
      !['', ...historySymbols].includes(f.symbol) || !['', ...Object.keys(sideLabels)].includes(f.side) ||
      !['', ...Object.keys(roleLabels)].includes(f.role) || !['', ...Object.keys(statusLabels)].includes(f.status) ||
      typeof f.order !== 'string' || f.order.length > 64 || typeof f.startDay !== 'string' || typeof f.endDay !== 'string') return null
  try {
    historyTerms(f, saved.tab === 'executions')
    return {tab:saved.tab, filters:Object.fromEntries(Object.keys(historyDefaults()).map(k=>[k,f[k]]))}
  } catch { return null }
}

export function datePreset(days, now = Date.now()) {
  if (!days) return { startDay: '', endDay: '' }
  const endDay = chartDate(now, historyZone, 'YYYY-MM-DD')
  return { startDay: shiftDay(endDay, 1 - days), endDay }
}

export function historyTerms(filters, fills) {
  const terms = {}
  const add = (key, value) => { if (value) terms[key] = value }
  add('account', filters.account)
  add('symbol', filters.symbol)
  add('side', filters.side)
  if (fills) add('role', filters.role)
  else add('status', filters.status)
  add('order', filters.order.trim())
  if (filters.startDay) terms.startSec = dayBoundary(filters.startDay, historyZone) / 1000
  if (filters.endDay) terms.endSec = dayBoundary(shiftDay(filters.endDay, 1), historyZone) / 1000
  if ([terms.startSec, terms.endSec].some(t => t !== undefined && (!Number.isSafeInteger(t) || t < 0)) ||
      (terms.startSec !== undefined && terms.endSec !== undefined && terms.startSec >= terms.endSec))
    throw Error('请选择有效日期，结束日期须在开始日期当天或之后')
  return terms
}

export function historyPath(fills, terms) {
  const search = Object.entries(terms).map(([key, value]) => key + '=' + encodeURIComponent(value)).join('&')
  return '/orders/' + (fills ? 'executions' : 'history') + (search ? '?' + search : '')
}

export function orderStatusText(row) {
  const partial = row.filled !== '0' && row.remaining !== '0'
  if (row.state === 'open') return row.filled === '0' ? '挂单中' : '部分成交'
  if (partial && row.state === 'cancelled') return '部分成交后撤单'
  if (partial && row.state === 'expired') return '部分成交后到期'
  return statusLabels[row.state] || row.state
}

function validExecution(row) {
  if (!validOrderFill(row) || !historySymbols.includes(row.symbol) || !['buy', 'sell'].includes(row.side) ||
      !['open','close'].includes(row.intent) || typeof row.order !== 'string' || !row.order || row.order.length > 64 ||
      !['ms','s'].includes(row.precision) || (row.precision === 's' && row.atMs % 1000 !== 0)) return false
  if (row.wallet === 'futures' ? row.venue !== 'perp' :
      row.venue !== 'spot' || row.intent !== 'open' || !['spot', 'margin:' + row.symbol].includes(row.wallet)) return false
  if (row.commission) {
    const expected=row.venue==='spot' && row.side==='buy'?row.symbol:'USDT'
    if ((row.commission.bnbDiscount?.standardAsset || row.commission.asset)!==expected) return false
  }
  return row.realizedPnl === null || (row.intent === 'close' && typeof row.realizedPnl === 'string' &&
    /^-?\d{1,20}(\.\d{1,8})?$/.test(row.realizedPnl))
}

export function validHistoryPage(page, owner, terms, fills) {
  if (page?.owner !== owner || !Array.isArray(page.items)) return false
  const matches = page.items.every((r, i, rows) => {
    if (!(fills ? validExecution(r) : validOrderRecord(r))) return false
    const time = fills ? Math.floor(r.atMs / 1000) : r.created
    const wallet = marginSymbol(r.wallet) ? 'margin' : r.wallet
    if ((terms.account && wallet !== terms.account) || (terms.symbol && r.symbol !== terms.symbol) ||
        (terms.side && r.side !== terms.side) || (terms.order && (fills ? r.order : r.id) !== terms.order) ||
        (terms.role && r.role !== terms.role) || time < (terms.startSec ?? 0) || time >= (terms.endSec ?? Infinity)) return false
    if (terms.status === 'partial' && (r.state !== 'open' || r.filled === '0')) return false
    if (terms.status === 'has_fill' && r.filled === '0') return false
    if (terms.status && !['partial','has_fill'].includes(terms.status) && r.state !== terms.status) return false
    if (!i) return true
    const last = rows[i-1]
    if (r.seq === last.seq) return fills && last.side === 'buy' && r.side === 'sell'
    return r.seq.length < last.seq.length || (r.seq.length === last.seq.length && r.seq < last.seq)
  })
  const last = page.items[page.items.length-1]
  return matches && (page.next === null || (!!last && page.next === (fills ? last.seq + ':' + last.side : last.seq)))
}
