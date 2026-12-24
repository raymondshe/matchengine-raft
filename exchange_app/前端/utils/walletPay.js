import Decimal from 'decimal.js'
export const paymentAssets = ['USDT', 'BTC', 'ETH', 'BNB', 'SOL']
const uuid = s => typeof s === 'string' && /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(s)
const seq = n => typeof n === 'string' && /^[1-9]\d{0,18}$/.test(n)
const money = n => typeof n === 'string' && /^(0|[1-9]\d{0,10})(\.\d{1,8})?$/.test(n)
const time = n => Number.isSafeInteger(n) && n > 0
export function payAmount(input) {
  const s = typeof input === 'string' && input.trim()
  if (!s || !/^(?:\d{1,10}(?:\.\d{0,8})?|\.\d{1,8})$/.test(s)) return ''
  const n = new Decimal(s)
  return n.gt(0) && n.lte('1000000000') ? n.toFixed() : ''
}
export function parsePayCode(text) {
  const s = typeof text === 'string' && text.trim()
  return s && s.startsWith('XLP1-') && uuid(s.slice(5)) ? s.slice(5) : ''
}
export function validTerms(q) {
  return uuid(q?.id) && uuid(q.recipient) && paymentAssets.includes(q.asset) &&
    !!q.amount && payAmount(q.amount) === q.amount && time(q.expires)
}
export function sameTerms(a,b) {
  return validTerms(a) && validTerms(b) &&
    ['id','recipient','amount','asset','expires'].every(k => a[k] === b[k])
}
export function validPreview(p,owner,id) {
  return uuid(owner) && p?.owner===owner && validTerms(p.terms) && p.terms.id===id &&
    p.terms.recipient!==owner && time(p.serverNow) && p.terms.expires>p.serverNow &&
    typeof p.recipientName==='string' && money(p.available) &&
    p.sufficient===new Decimal(p.available).gte(p.terms.amount) &&
    typeof p.whitelist==='boolean' && Number.isSafeInteger(p.holdUntil) && p.holdUntil>=0
}
export function validChallenge(c,owner,q) {
  return c?.owner===owner && sameTerms(c.terms,q) && uuid(c.challenge) &&
    typeof c.authenticatorRequired==='boolean' && ['local-mailbox','smtp'].includes(c.delivery) &&
    time(c.serverNow) && time(c.resendAt) && c.expires>c.serverNow &&
    time(c.expires) && c.expires<=q.expires && c.expires<=c.serverNow+600
}
const positive=s=>typeof s==='string' && s!=='' && payAmount(s)===s
const nonnegative=s=>s==='0' || positive(s)
export function unreturned(r) {
  if (!r || r.refund!==undefined || !positive(r.amount)) return ''
  if (r.returned===undefined) return r.amount
  if (!positive(r.returned) || new Decimal(r.amount).lt(r.returned)) return ''
  return new Decimal(r.amount).minus(r.returned).toFixed()
}
function checkedLink(r) {
  if (r.refund===undefined) return unreturned(r)!==''
  const v=r.refund
  return r.returned===undefined && uuid(v?.original) && r.id!==v.original &&
    nonnegative(v.prior) && positive(v.total) && positive(v.cumulative) && nonnegative(v.remaining) &&
    new Decimal(v.prior).plus(r.amount).eq(v.cumulative) && new Decimal(v.cumulative).plus(v.remaining).eq(v.total)
}
export function validPayment(r,owner,q) {
  return uuid(owner) && r?.owner===owner && uuid(r.id) && seq(r.seq) && seq(r.movement) &&
    uuid(r.recipient) && uuid(r.sender) && r.recipient!==r.sender && time(r.created) &&
    (r.state==='sent' && r.sender===owner || r.state==='received' && r.recipient===owner) &&
    paymentAssets.includes(r.asset) && !!r.amount && payAmount(r.amount)===r.amount && r.fee==='0' &&
    checkedLink(r) && (!q || !r.refund && validTerms(q) && r.state==='sent' && r.id===q.id && r.recipient===q.recipient &&
      r.asset===q.asset && r.amount===q.amount && r.created<q.expires)
}
export function validPayments(page,owner,id='',original='') {
  return page?.owner===owner && time(page.serverNow) && Array.isArray(page.items) &&
    page.items.every(r=>validPayment(r,owner) && (!id || r.id===id) && (!original || r.refund?.original===original)) &&
    (page.next===null || seq(page.next) && page.next===page.items.at(-1)?.seq) &&
    Array.isArray(page.pending) && page.pending.every(q=>validTerms(q) && q.recipient===owner)
}
// A lost response is resolved by reading the original receipt. Never replay a payment silently.
export function recoveryItem(owner,q,nonce) {
  if (!uuid(owner) || !validTerms(q) || q.recipient===owner ||
    typeof nonce!=='string' || !/^[a-zA-Z0-9._:-]{12,96}$/.test(nonce)) return null
  const { id, recipient, asset, amount, expires } = q
  return {owner,nonce,terms:{id,recipient,asset,amount,expires}}
}
export function durationLeft(end,now) {
  const seconds=Math.max(0,end-now)
  return [Math.floor(seconds/60),seconds%60].map(n=>String(n).padStart(2,'0')).join(':')
}
