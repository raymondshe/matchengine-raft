import Decimal from 'decimal.js'

const Money = Decimal.clone({ precision: 64 })
export const marginEffects = {
  NO_SIDE_EFFECT: '普通',
  MARGIN_BUY: '自动借款',
  AUTO_REPAY: '自动还款',
  AUTO_BORROW_REPAY: '自动借还'
}
export const loanSources = {
  manual: '手动',
  wallet_repay:'多账户还款',
  exit: '逐仓结算',
  order: '委托借款',
  condition:'条件单借款',
  condition_surplus:'退还备用借款',
  fill: '成交还款',
  expiry: '到期退还',
  gtd: '定时到期还款',
  cancel: '撤单退还',
  amend: '改单退还',
  price_improvement: '成交价差退还',
  liquidation: '逐仓清算',
  migration: '期初结转'
}
export const canBorrow = (effect) => effect === 'MARGIN_BUY' || effect === 'AUTO_BORROW_REPAY'
export const canRepay = (effect) => effect === 'AUTO_REPAY' || effect === 'AUTO_BORROW_REPAY'
export function marginEstimate(order, account, quote = null) {
  const buy = order.side === 'buy'
  const spend = buy ? 'USDT' : order.symbol,
    receive = buy ? order.symbol : 'USDT'
  if ((account?.symbol && account.symbol!==order.symbol) || !account?.assets?.[spend] || !account.assets[receive]) throw Error('逐仓账户尚未同步')
  const required = quote ? new Money(quote.locked) : buy
    ? new Money(order.quantity).times(order.price).toDecimalPlaces(8, Decimal.ROUND_DOWN)
    : new Money(order.quantity)
  const own = new Money(quote ? quote.available : account.assets[spend].free)
  const borrow = Money.max(0, required.minus(own))
  if (borrow.gt(0)) {
    if (!canBorrow(order.sideEffectType)) throw Error('逐仓可用 ' + spend + ' 不足')
    if (!account.fresh) throw Error('标记价待更新，暂缓借款')
    if (borrow.gt(account.assets[spend].maxBorrow))
      throw Error('所需借款超过当前可借 ' + spend + ' 额度')
  }
  return { spend, receive, borrow: borrow.toFixed(), repay: canRepay(order.sideEffectType) }
}
export function matchesLoanReceipt(receipt, body) {
  if (!receipt || !/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i.test(receipt.id) ||
      receipt.asset !== body.asset || typeof receipt.amount !== 'string' ||
      !/^\d+(?:\.\d{1,8})?$/.test(receipt.amount)) return false
  // The single-market server issued these exact receipts before wallets were added to the response.
  const legacy = body.symbol === 'ETH' && !('symbol' in receipt) && !('wallet' in receipt)
  if (!legacy && (receipt.symbol !== body.symbol || receipt.wallet !== 'margin:' + body.symbol)) return false
  const amount = new Money(receipt.amount)
  if (!amount.gt(0)) return false
  if (body.kind === 'borrow') return amount.eq(body.quantity)
  return body.kind === 'repay' && (body.repayAll === true || amount.lte(body.quantity))
}
export function marginDebtAtQuotes(account, prices, legacy = '0', accounts) {
  const rows = accounts ? Object.values(accounts).flatMap(a=>Object.entries(a.assets)) :
    account ? Object.entries(account.assets) : [['USDT', { owed: legacy }]]
  let total = new Money(0)
  for (const [asset, { owed }] of rows) {
    if (new Money(owed).isZero()) continue
    if (!(Number(prices[asset]) > 0)) return null
    total = total.plus(new Money(owed).times(prices[asset]))
  }
  return total.toNumber()
}

export function replacementBorrowCap(order, proposed, free) {
  if (proposed.method !== 'replace' || !canBorrow(order.margin_effect)) return null
  const refund = new Money(order.reserve).minus(order.repay_on_cancel ? order.borrow_reserve : 0)
  return Money.max(0, new Money(proposed.reserve).minus(refund).minus(free)).toFixed()
}
