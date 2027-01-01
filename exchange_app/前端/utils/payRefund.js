import Decimal from 'decimal.js'
import { payAmount, validPayment, unreturned } from './walletPay.js'
const uuid = (s) => typeof s === 'string' && /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/.test(s)
const fields = ['original', 'sender', 'recipient', 'asset', 'total', 'prior', 'amount']
const positive = (n) => typeof n === 'string' && n.length > 0 && payAmount(n) === n
const validTerms = (q) =>
  uuid(q?.original) &&
  uuid(q.sender) &&
  uuid(q.recipient) &&
  q.sender !== q.recipient &&
  ['USDT', 'BTC', 'ETH', 'BNB', 'SOL'].includes(q.asset) &&
  positive(q.total) &&
  (q.prior === '0' || positive(q.prior)) &&
  positive(q.amount) &&
  new Decimal(q.amount).plus(q.prior).lte(q.total)
const clock = (n) => Number.isSafeInteger(n) && n > 0
export const sameRefund = (a, b) => validTerms(a) && validTerms(b) && fields.every((k) => a[k] === b[k])
export function refundTerms(row, owner, input) {
  if (!validPayment(row, owner) || row.state !== 'received' || row.refund) return null
  const amount = payAmount(input)
  if (!amount || new Decimal(unreturned(row)).lt(amount)) return null
  return {
    original: row.id,
    sender: owner,
    recipient: row.sender,
    asset: row.asset,
    total: row.amount,
    prior: row.returned || '0',
    amount
  }
}
export function validRefundPreview(v, q) {
  return (
    sameRefund(v?.terms, q) &&
    v.owner === q.sender &&
    clock(v.serverNow) &&
    v.remaining === new Decimal(q.total).minus(q.prior).minus(q.amount).toFixed() &&
    typeof v.available === 'string' &&
    /^(0|[1-9]\d{0,10})(\.\d{1,8})?$/.test(v.available) &&
    v.sufficient === new Decimal(v.available).gte(q.amount) &&
    typeof v.whitelist === 'boolean' &&
    Number.isSafeInteger(v.holdUntil) &&
    v.holdUntil >= 0
  )
}
export function validRefundChallenge(v, q) {
  return (
    sameRefund(v?.terms, q) &&
    v.owner === q.sender &&
    uuid(v.challenge) &&
    typeof v.authenticatorRequired === 'boolean' &&
    ['smtp', 'local-mailbox'].includes(v.delivery) &&
    typeof v.email === 'string' &&
    clock(v.serverNow) &&
    clock(v.resendAt) &&
    clock(v.expires) &&
    v.resendAt <= v.expires &&
    v.expires > v.serverNow &&
    v.expires <= v.serverNow + 600
  )
}
export function matchesRefund(item, q) {
  return (
    validTerms(q) &&
    validPayment(item, q.sender) &&
    item.state === 'sent' &&
    item.refund?.original === q.original &&
    item.refund.total === q.total &&
    item.refund.prior === q.prior &&
    item.recipient === q.recipient &&
    item.amount === q.amount &&
    item.asset === q.asset
  )
}
export function refundRecovery(owner, q, nonce) {
  if (
    !validTerms(q) ||
    q.sender !== owner ||
    typeof nonce !== 'string' ||
    !/^[a-zA-Z0-9._:-]{12,96}$/.test(nonce)
  )
    return null
  const terms = {}
  for (const k of fields) terms[k] = q[k]
  return { owner, terms, nonce }
}
