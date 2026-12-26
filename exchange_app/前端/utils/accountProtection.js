import { chartDate } from './chart.js'

const timestamps = (n) => Number.isSafeInteger(n) && n > 0
export function protectionDeadlineText(ms) {
  return chartDate(Math.ceil(ms / 1000) * 1000, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
}

export function validProtectionReceipt(data, action) {
  const impact = data?.impact
  if (!data || !['disable', 'restore'].includes(action) || data.action !== action ||
      typeof data.id !== 'string' || !/^[1-9]\d{0,18}$/.test(data.id) || typeof data.owner !== 'string' || !data.owner ||
      !timestamps(data.disabledMs) || !timestamps(data.restoreAfterMs) ||
      data.restoreAfterMs <= data.disabledMs || !impact) return false
  const counts = ['orders', 'spotPlans', 'positionPlans', 'closeBatches', 'ads', 'escrows',
    'positions', 'withdrawalsReturned', 'withdrawalsInFlight']
  if ('convertPlans' in impact) counts.push('convertPlans')
  if (!counts.every((k) => Number.isSafeInteger(impact[k]) && impact[k] >= 0) ||
      !Array.isArray(impact.returned) || !impact.returned.every((r) => r && ['ETH','BTC','SOL','BNB','USDT'].includes(r.asset) &&
        typeof r.amount === 'string' && /^(?:0|[1-9]\d*)(?:\.\d{1,8})?$/.test(r.amount))) return false
  return action === 'disable' || (timestamps(data.restoredMs) && data.restoredMs >= data.restoreAfterMs &&
    timestamps(data.outboundAfterMs) && data.outboundAfterMs > data.restoredMs)
}
