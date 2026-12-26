import Decimal from 'decimal.js'
import { paymentAssets } from './walletPay.js'
import { beijing } from './tradeCooling.js'
const D = Decimal.clone({ precision: 60 })
export const root = '/wallets/outbound'
export const coins = paymentAssets
export const time = (s) => beijing(s * 1000)
export const coinLabel = (a) => (a === 'ALL' ? '全部币种' : a)
export const value = (v) => (v === null ? '未设置' : v)
export const kindLabel = { c2c: 'C2C 卖出', withdrawal: '提币含手续费', pay: '站内付款' }
export const phaseLabel = { hold: '占用', settled: '已转出', released: '已释放' }
const id = (s) => typeof s === 'string' && /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(s)
const seq = (n) => typeof n === 'string' && /^[1-9]\d{0,18}$/.test(n)
const money = (n) => typeof n === 'string' && /^(0|[1-9]\d{0,36})(?:\.\d{1,8})?$/.test(n)
const timestamp = (n) => Number.isSafeInteger(n) && n > 0 && n < 253400000000
export function normalize(s) {
  if (typeof s !== 'string' || !/^(?:\d{1,10}(?:\.\d{0,8})?|\.\d{1,8})$/.test(s.trim())) return ''
  const n = new D(s.trim())
  return n.lte('1000000000') ? n.toFixed() : ''
}
const amount = (n) => money(n) && normalize(n) === n
const cap = (n) => n === null || amount(n)
export function validTerms(q) {
  if (!q || !(seq(q.revision) || q.revision === '0')) return false
  if (q.action === 'lock')
    return q.asset === 'ALL' && q.amount === '' && Number.isInteger(q.days) && q.days >= 1 && q.days <= 7
  if (!coins.includes(q.asset) || q.days !== 0) return false
  return q.action === 'cancel'
    ? q.amount === ''
    : q.action === 'limit' && (amount(q.amount) || q.amount === 'none')
}
export function intent(owner, nonce, q) {
  if (!id(owner) || !validTerms(q) || typeof nonce !== 'string' || !/^[a-zA-Z0-9._:-]{12,96}$/.test(nonce))
    return null
  const { revision, asset, action, amount, days } = q
  return { owner, nonce, terms: { revision, asset, action, amount, days } }
}
export function validSummary(s, owner, now) {
  return (
    id(owner) &&
    timestamp(now) &&
    s?.uid === owner &&
    (s.revision === '0' || seq(s.revision)) &&
    (s.lockedUntil === 0 || (timestamp(s.lockedUntil) && s.lockedUntil > now)) &&
    Array.isArray(s.assets) &&
    s.assets.length === coins.length &&
    coins.every((coin) => {
      const r = s.assets.find((a) => a?.asset === coin)
      return (
        r &&
        cap(r.limit) &&
        money(r.held) &&
        money(r.settled) &&
        (r.limit === null
          ? r.remaining === null
          : r.remaining === D.max(0, new D(r.limit).minus(r.held).minus(r.settled)).toFixed()) &&
        (r.nextExpiry === null
          ? r.settled === '0'
          : timestamp(r.nextExpiry) && r.nextExpiry > now && r.settled !== '0') &&
        (r.pending === null ||
          (r.limit !== null &&
            timestamp(r.pending?.starts) &&
            r.pending.starts > now &&
            cap(r.pending.limit) &&
            (r.pending.limit === null || new D(r.pending.limit).gt(r.limit))))
      )
    })
  )
}
export function validItem(r, owner, q) {
  if (
    !id(r?.id) ||
    r.owner !== owner ||
    !seq(r.seq) ||
    !seq(r.revision) ||
    !timestamp(r.created) ||
    !timestamp(r.starts) ||
    typeof r.authenticator !== 'boolean' ||
    !cap(r.prior) ||
    !cap(r.amount)
  )
    return false
  if (
    q &&
    (!validTerms(q) ||
      q.action !== r.action ||
      q.asset !== r.asset ||
      r.revision !== new D(q.revision).plus(1).toFixed())
  )
    return false
  if (r.action === 'lock') {
    const d = (r.ends - r.created) / 86400
    return (
      r.asset === 'ALL' &&
      r.prior === null &&
      r.amount === null &&
      r.starts === r.created &&
      timestamp(r.ends) &&
      Number.isInteger(d) &&
      d >= 1 &&
      d <= 7 &&
      (!q || d === q.days)
    )
  }
  if (!coins.includes(r.asset) || r.ends !== 0) return false
  if (r.action === 'cancel') return r.prior !== null && r.prior === r.amount && r.starts === r.created
  const delay = r.prior !== null && (r.amount === null || new D(r.amount).gt(r.prior))
  return (
    r.action === 'limit' &&
    r.prior !== r.amount &&
    r.starts === r.created + (delay ? 86400 : 0) &&
    (!q || q.amount === (r.amount ?? 'none'))
  )
}
export function validChallenge(r, op) {
  const q = op?.terms
  return (
    validTerms(q) &&
    r?.owner === op.owner &&
    id(r.challenge) &&
    timestamp(r.serverNow) &&
    timestamp(r.expires) &&
    timestamp(r.resendAt) &&
    r.expires > r.serverNow &&
    r.expires <= r.serverNow + 600 &&
    typeof r.authenticatorRequired === 'boolean' &&
    typeof r.description === 'string' &&
    r.description.length > 0 &&
    Object.keys(q).every((k) => r.terms?.[k] === q[k])
  )
}
export function validEvent(r, owner, asset) {
  return (
    id(r?.id) &&
    r.owner === owner &&
    seq(r.seq) &&
    timestamp(r.at) &&
    money(r.quantity) &&
    new D(r.quantity).gt(0) &&
    r.asset === asset &&
    ['withdrawal', 'pay', 'c2c'].includes(r.kind) &&
    ['settled', 'hold', 'released'].includes(r.phase) &&
    typeof r.active === 'boolean' &&
    (r.kind !== 'pay' || r.phase === 'settled') &&
    (r.phase !== 'released' || !r.active) &&
    (r.kind !== 'c2c' || r.asset === 'USDT')
  )
}
export function title(r) {
  if (r.action === 'lock') return '锁定转出 ' + (r.ends - r.created) / 86400 + ' 天'
  if (r.action === 'cancel') return '撤回待生效的变更'
  if (r.amount === null) return '取消个人限额'
  return (r.prior === null ? '设置' : r.starts > r.created ? '调高' : '调低') + '限额'
}
export function usageRate(r) {
  return r?.limit === null
    ? 0
    : r?.limit === '0'
      ? 100
      : D.min(100, new D(r.limit).minus(r.remaining).mul(100).div(r.limit)).toNumber()
}
export function effective(q, old) {
  if (q.action === 'lock') return '立即锁定 ' + q.days + ' 天，不能提前解除'
  if (q.action === 'cancel') return '立即撤回，原限额继续有效'
  if (q.amount === 'none') return '24 小时后取消限额'
  return old !== null && new D(q.amount).gt(old) ? '24 小时后生效，可在生效前撤回' : '立即生效'
}
