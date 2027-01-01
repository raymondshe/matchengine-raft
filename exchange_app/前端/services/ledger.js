import { accountNames, featured } from '../data/coins.js'
import { amount, requireThat, credit, flow, id } from './ledger/money.js'
import { settleOrders } from './ledger/trading.js'
import { settleConversions } from './ledger/conversion.js'
import { expireP2P } from './ledger/p2p.js'
import { settleMargin } from './ledger/margin.js'

export { placeSpot, placeFuture, positionPnl, closeFuture, cancelOrder } from './ledger/trading.js'
export {
  convertQuote,
  convert,
  createConversionPlan,
  resumeConversionPlan,
  cancelConversionPlan
} from './ledger/conversion.js'
export { subscribeEarn, interest, redeemEarn } from './ledger/earn.js'
export { createP2P, finishP2P } from './ledger/p2p.js'
export { marginDebt, marginAction } from './ledger/margin.js'

export function newAccount() {
  return {
    version: 1,
    sequence: 0,
    name: '模拟交易员',
    hidden: false,
    favorites: [...featured],
    readAt: 0,
    bookmarks: [],
    wallets: {
      spot: { USDT: 10000, BTC: 0.08, ETH: 1.2, BNB: 2, SOL: 6 },
      funding: { USDT: 1000 },
      futures: { USDT: 2000 }
    },
    orders: [],
    flows: [],
    positions: [],
    savings: [],
    alerts: [],
    p2p: [],
    fiat: 50000,
    margin: {},
    strategies: [],
    posts: [],
    liked: [],
    savedPosts: [],
    comments: []
  }
}

export function moveFunds(book, { mode, from, to, asset, quantity, network }, now = Date.now()) {
  const n = amount(quantity)
  requireThat(['deposit', 'withdraw', 'transfer'].includes(mode), '操作类型无效')
  requireThat(mode !== 'transfer' || from !== to, '请选择两个不同账户')
  requireThat((from !== 'futures' && to !== 'futures') || asset === 'USDT', 'U 本位合约账户仅支持 USDT')
  if (mode !== 'deposit') credit(book, from, asset, n.neg())
  if (mode !== 'withdraw') credit(book, to, asset, n)
  if (mode === 'transfer') {
    flow(book, '划转', from, asset, n.neg(), '转至' + accountNames[to], now)
    flow(book, '划转', to, asset, n, '来自' + accountNames[from], now)
  } else {
    flow(
      book,
      mode === 'deposit' ? '模拟充币' : '模拟提币',
      mode === 'deposit' ? to : from,
      asset,
      mode === 'deposit' ? n : n.neg(),
      network || '本机模拟',
      now
    )
  }
}

export function setAlert(book, symbol, target, above, now = Date.now()) {
  const value = amount(target, '提醒价格', 12).toNumber()
  book.alerts.unshift({ id: id(book, 'AL'), symbol, target: value, above, at: now, firedAt: 0 })
}

export function settle(book, quotes, marks, now = Date.now()) {
  const orders = settleOrders(book, quotes, marks, now)
  const expired = expireP2P(book, now)
  const margin = settleMargin(book, quotes, now)
  const conversions = settleConversions(book, quotes, now)
  let changed = orders || expired || margin || conversions
  for (const alert of book.alerts) {
    const q = quotes[alert.symbol]
    if (!q || alert.firedAt || q.at < alert.at) continue
    if (alert.above ? q.price >= alert.target : q.price <= alert.target) {
      Object.assign(alert, { firedAt: now, actual: q.price })
      changed = true
    }
  }
  return changed
}
