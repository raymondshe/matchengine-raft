import { pendingFingerprint } from './pending.js'
import { channelNames } from './p2pQuote.js'

const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i
const rail = (k) => Object.prototype.hasOwnProperty.call(channelNames, k)
export const methodId = (seed) => {
  const h = pendingFingerprint(seed).slice(7)
  return [
    h.slice(0, 8),
    h.slice(8, 12),
    '4' + h.slice(13, 16),
    '8' + h.slice(17, 20),
    h.slice(20, 32)
  ].join('-')
}
export function reference(r) {
  if (!r || !uuid.test(r.id) || !Number.isSafeInteger(r.revision) || r.revision < 1 || r.removed)
    throw Error('请重新选择有效的收款方式')
  return { id: r.id, revision: r.revision }
}
export function validCard(r) {
  return (
    !!r &&
    uuid.test(r.id) &&
    Number.isSafeInteger(r.revision) &&
    r.revision > 0 &&
    rail(r.channel) &&
    typeof r.label === 'string' &&
    typeof r.masked === 'string' &&
    typeof r.hasQr === 'boolean'
  )
}
export function salePayment(selected, text) {
  if (selected) return { payee: reference(selected) }
  const payment = String(text || '').trim()
  if (!payment) throw Error('请选择收款账户或填写本单收款资料')
  return { payment }
}
export function payeeCommand(action, id, revision, channel, raw = {}) {
  if (
    !uuid.test(id) ||
    !rail(channel) ||
    !Number.isSafeInteger(revision) ||
    !(action === 'add' ? revision === 0 : ['edit', 'remove'].includes(action) && revision > 0)
  )
    throw Error('收款方式已变化，请重新读取')
  const body = { kind: 'c2c_payee', action, id, revision, channel }
  if (action === 'remove') return body
  const fields = Object.fromEntries(
    ['label', 'account', 'bank', 'qr'].map((k) => [k, String(raw[k] || '').trim()])
  )
  if (channel === 'bank') {
    fields.account = fields.account.replace(/[ -]/g, '')
    if (!fields.bank || !/^\d{6,34}$/.test(fields.account)) throw Error('请填写银行名称和有效的银行账号')
    fields.qr = ''
  } else {
    fields.bank = ''
    if (!fields.account && !fields.qr) throw Error('请填写收款账号或添加收款码')
  }
  body.fields = fields
  return body
}
export function operationTerms(body) {
  return { action: body.action, id: body.id, revision: body.revision }
}
export function matchesOperation(op, result) {
  return (
    result?.id === op.id &&
    result.paymentMethodAction === op.action &&
    result.revision === (result.abandoned || op.action === 'remove' ? op.revision : op.revision + 1)
  )
}
export function qrImage(reply) {
  if (
    reply?.mime !== 'image/png' ||
    typeof reply.base64 !== 'string' ||
    !reply.base64.startsWith('iVBORw0KGgo') ||
    reply.base64.length > 200000 ||
    !/^[A-Za-z0-9+/]+=*$/.test(reply.base64)
  )
    throw Error('收款码图片回执无效')
  return 'data:image/png;base64,' + reply.base64
}
