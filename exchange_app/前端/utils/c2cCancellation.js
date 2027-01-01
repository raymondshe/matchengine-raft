export const cancelReasons = {
  buyer_changed: '我改变了购买计划',
  buyer_payment: '我无法使用所选付款方式',
  seller_requested: '卖方要求我取消',
  seller_details: '卖方收款信息有问题',
  seller_silent: '卖方未回复订单聊天'
}
export const reasonLabel = (key) => cancelReasons[key] || ({ buyer_cancel: '买方取消', unpaid_expiry: '付款期限已过' }[key] || '取消原因待核对')
export const cancelStates = {
  waiting: '等待卖方确认', direct: '买方已取消', accepted: '卖方已同意取消', automatic: '卖方超时，订单已取消',
  unanswered: '卖方未回复，订单已取消', withdrawn: '买方已撤回取消申请', paid: '买方已登记付款',
  review: '订单已进入托管复核', expired: '付款超时，订单已到期'
}
export const cancelNotices = { confirm: '确认请求', accepted: '卖方已同意', automatic: '确认已到期', withdrawn: '买方已撤回' }
export function validCancelId(id) {
  return typeof id === 'string' && /^[1-9]\d{0,18}$/.test(id) &&
    (id.length < 19 || id <= '9223372036854775807')
}
function positiveAmount(value) {
  return typeof value === 'string' && /^(0|[1-9]\d*)(\.\d{1,8})?$/.test(value) && /[1-9]/.test(value)
}
export function validCancelQuote(q, owner, order) {
  return typeof owner === 'string' && !!owner && !!order?.id && q?.owner === owner && q.order === order.id &&
    positiveAmount(order.quantity) && positiveAmount(order.fiat) && q.quantity === order.quantity && q.fiat === order.fiat &&
    Number.isSafeInteger(q.serverTime) && q.serverTime > 0 && Number.isSafeInteger(q.deadline) &&
    q.deadline === order.deadline * 1000 && q.deadline > q.serverTime &&
    Number.isSafeInteger(q.responseMs) && q.responseMs > 0 && typeof q.silent === 'boolean' && typeof q.taker === 'boolean' &&
    q.quota?.owner === owner && Number.isSafeInteger(q.quota.limit) && q.quota.limit > 0 &&
    ['buyer', 'seller'].every(k=>Number.isSafeInteger(q.quota[k]) && q.quota[k]>=0)
}
export function cancelOutcome(reason, quote) {
  if (!quote || !Object.prototype.hasOwnProperty.call(cancelReasons,reason)) return ''
  if (reason.startsWith('buyer_')) return 'direct'
  return reason === 'seller_silent' && quote.silent ? 'unanswered' : 'waiting'
}
