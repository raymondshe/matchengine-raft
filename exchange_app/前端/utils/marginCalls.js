import { venueSymbols } from './venueMarkets.js'

const uuid = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i
const revision = /^(0|[1-9]\d{0,18})$/
const decimal = /^\d+(?:\.\d{1,8})?$/
export const callHours = [1, 4, 12, 24]
export const callRatio = percent => (percent / 100).toFixed(2)
export function callThreshold(input) {
  if (!/^\d(?:\.\d{1,2})?$/.test(String(input).trim())) return null
  const [whole, fraction = ''] = String(input).trim().split('.')
  const n = Number(whole) * 100 + Number(fraction.padEnd(2, '0'))
  return n >= 111 && n <= 200 ? n : null
}
export function validCallSettings(rule) {
  if (!rule || typeof rule.revision !== 'string' || !revision.test(rule.revision) ||
      rule.minPercent !== 111 || rule.maxPercent !== 200 || !Number.isInteger(rule.thresholdPercent) ||
      rule.thresholdPercent < 111 || rule.thresholdPercent > 200 || !callHours.includes(rule.repeatHours)) return false
  return rule.revision === '0' ? rule.thresholdPercent === 122 && rule.repeatHours === 24 && rule.changedMs === null && rule.nextChangeMs === null :
    Number.isSafeInteger(rule.changedMs) && rule.changedMs > 0 && rule.nextChangeMs === rule.changedMs + 3600000
}
export function validMarginCall(r, owner, symbol) {
  const amount = n => typeof n === 'string' && decimal.test(n)
  const positiveSeq = n => typeof n === 'string' && n !== '0' && revision.test(n)
  return !!r && r.owner === owner && venueSymbols.margin.includes(r.symbol) && (!symbol || symbol === r.symbol) &&
    typeof r.id === 'string' && uuid.test(r.id) && positiveSeq(r.seq) && positiveSeq(r.cycle) &&
    ['call', 'liquidation'].includes(r.severity) && callHours.includes(r.repeatHours) && Number.isInteger(r.thresholdPercent) &&
    r.thresholdPercent >= 111 && r.thresholdPercent <= 200 && typeof r.ruleRevision === 'string' && revision.test(r.ruleRevision) &&
    amount(r.markPrice) && Number(r.markPrice) > 0 && amount(r.assetValue) && amount(r.debtValue) && amount(r.ratio) &&
    Number(r.ratio) <= (r.severity === 'liquidation' ? 110 : r.thresholdPercent) / 100 &&
    Number.isSafeInteger(r.createdMs) && Number.isSafeInteger(r.markTime) && r.markTime > 0 &&
    r.createdMs >= r.markTime && r.createdMs - r.markTime <= 90000 && typeof r.read === 'boolean' &&
    (r.outcome === null ? r.closedMs === null : ['recovered','repaid'].includes(r.outcome) && r.closedMs >= r.createdMs) &&
    ['queued','sending','sent','unbound','obsolete'].includes(r.mail?.state) &&
    (r.mail.state !== 'sent' || ['smtp','local-mailbox'].includes(r.mail.transport))
}
export const callLabel = severity => severity === 'liquidation' ? '已触及强平线' : '资产负债比预警'
export function mailLabel(mail) {
  if (mail?.state === 'sent') return mail.transport === 'smtp' ? '邮件中继已接收' : '已投递本地测试信箱'
  return {queued:'邮件待投递',sending:'邮件投递中',obsolete:'已有更新通知',unbound:'账户尚未绑定邮箱'}[mail?.state] || ''
}
