export const exitStates = {closing:'正在下架广告', held:'保证金待复核', done:'退保完成'}
export const exitHolds = {account:'账户仍受限制', after_sale:'订单售后尚未结案', claim:'保证金赔付待复核', window:'售后保障期内'}
export const exitLabel = entry => entry.hold === 'window' ? exitHolds.window : exitStates[entry.status]
export function latestExit(account, receipt) {
  if (!receipt) return account
  if (!account) return receipt
  if (account.reference !== receipt.reference) return receipt.requestedMs > account.requestedMs ? receipt : account
  if (account.status === 'done') return account
  if (receipt.status === 'done') return receipt
  if (account.status === 'closing' && (receipt.status === 'held' || receipt.closedAds > account.closedAds)) return receipt
  return account
}
export function holdDuration(seconds) {
  if (seconds > 0 && seconds % 86400 === 0) return seconds / 86400 + ' 天'
  if (seconds > 0 && seconds % 3600 === 0) return seconds / 3600 + ' 小时'
  if (seconds > 0 && seconds % 60 === 0) return seconds / 60 + ' 分钟'
  return seconds + ' 秒'
}
const amount = value => typeof value === 'string' && /^(?:0|[1-9]\d*)(?:\.\d{1,8})?$/.test(value)
const has = (map,key) => Object.prototype.hasOwnProperty.call(map,key)
export function validExit(entry, owner) {
  return !!entry && entry.owner === owner && typeof entry.reference === 'string' && entry.reference.length === 36 &&
    has(exitStates, entry.status) && amount(entry.bondAtRequest) && amount(entry.inventoryReleased) &&
    Number.isSafeInteger(entry.closedAds) && entry.closedAds >= 0 && Number.isSafeInteger(entry.requestedMs) &&
    Number.isSafeInteger(entry.earliestRefundMs) && entry.earliestRefundMs >= entry.requestedMs &&
    (entry.status === 'done' ? amount(entry.returned) && Number.isSafeInteger(entry.finishedMs) : entry.returned === null && entry.finishedMs === null) &&
    (entry.status === 'held' ? has(exitHolds,entry.hold) : entry.hold === null)
}
export function exitBody(bond,reason) {
  const explanation = String(reason || '').trim()
  if (!explanation || Array.from(explanation).length > 240) throw Error('请填写 1 至 240 字的退出原因')
  if (!amount(bond.posted)) throw Error('请刷新后核对已锁定保证金')
  if (!Number.isSafeInteger(bond.refundHoldSeconds) || bond.refundHoldSeconds<0) throw Error('请刷新后核对售后保障期')
  return {kind:'merchant_exit', defer:true, previousExit:bond.exit?.reference || '', expectedBond:bond.posted, expectedHoldSeconds:bond.refundHoldSeconds, reason:explanation}
}
