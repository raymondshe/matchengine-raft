import Decimal from 'decimal.js'
import { earnRollModel } from '../../shared/security/earn-reinvest.js'
const N = Decimal.clone({ precision: 60 })
export const rollModel = earnRollModel(N)
const coins = ['USDT', 'BTC', 'ETH', 'BNB', 'SOL']
const money = (n) => typeof n === 'string' && /^(0|[1-9]\d{0,10})(\.\d{1,8})?$/.test(n)
const positive = (n) => money(n) && new N(n).gt(0)
const sequence = (n) => typeof n === 'string' && /^[1-9]\d{0,18}$/.test(n)
const key = (n) => typeof n === 'string' && /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(n)
const time = (n) => Number.isSafeInteger(n) && n > 0
const terms = (p) =>
  p &&
  key(p.product) &&
  coins.includes(p.asset) &&
  time(p.start) &&
  time(p.ends) &&
  p.ends > p.start &&
  p.ends - p.start <= 31536000 &&
  (p.ends - p.start) % 60 === 0 &&
  Number.isInteger(p.bps) &&
  p.bps >= 1 &&
  p.bps <= 2000
const accounts = ['spot', 'funding']
export const earnEvents = {
  subscribe: '活期申购',
  redeem: '主动赎回',
  collect: '领取奖励',
  reward: '自动发放',
  mature: '到期转回'
}
export const earnStates = { open: '可申购', paused: '暂停申购', full: '已满额', settling: '到期结算中' }
export const earnRate = (bps) => new N(bps).div(100).toFixed(2) + '%'
export const earnEstimate = (amount, bps, seconds) => {
  if (
    !positive(amount) ||
    !Number.isInteger(bps) ||
    bps < 1 ||
    bps > 2000 ||
    !time(seconds) ||
    seconds > 31536000
  )
    return '0'
  return new N(amount).times(bps).times(seconds).div(315360000000).toDecimalPlaces(8, N.ROUND_DOWN).toFixed()
}
export function validEarnOverview(r, owner) {
  if (
    !owner ||
    r?.owner !== owner ||
    r.scope !== 'mine' ||
    !time(r.time) ||
    !Array.isArray(r.products) ||
    r.products.length > 5 ||
    !coins.every((coin) => accounts.every((w) => money(r.funds?.[coin]?.[w])))
  )
    return false
  if (
    !r.products.every((p) => {
      const x = p?.position
      if (
        !terms(p) ||
        !rollModel.overview(p) ||
        p.start > r.time ||
        !time(p.revision) ||
        !positive(p.cap) ||
        !positive(p.personal) ||
        !money(p.remaining) ||
        !Object.prototype.hasOwnProperty.call(earnStates, p.state) ||
        !x ||
        ![x.principal, x.paid, x.pending, x.available].every(money)
      )
        return false
      if (
        new N(p.personal).gt(p.cap) ||
        new N(x.principal).gt(p.personal) ||
        new N(x.principal).add(p.remaining).gt(p.cap)
      )
        return false
      if (
        r.time >= p.ends !== (p.state === 'settling') ||
        (p.state === 'full' && p.remaining !== '0') ||
        (p.state === 'open' && p.remaining === '0')
      )
        return false
      if (x.principal === '0' ? x.next !== null || x.pending !== '0' : !time(x.next) || x.next > p.ends)
        return false
      const free = p.state === 'open' ? N.min(p.remaining, new N(p.personal).minus(x.principal)) : new N(0)
      return free.eq(x.available)
    })
  )
    return false
  return new Set(r.products.map((p) => p.asset)).size === r.products.length
}
export function earnLimit(p, funds, op, account) {
  if (op === 'redeem') return p.position.principal
  if (op !== 'subscribe' || !accounts.includes(account)) return '0'
  return N.min(p.position.available, funds[p.asset][account]).toFixed()
}
export function earnQuantity(raw, max) {
  if (
    typeof raw !== 'string' ||
    !/^(?:[0-9]{1,10}(?:\.[0-9]{1,8})?|\.[0-9]{1,8})$/.test(raw.trim()) ||
    !positive(max)
  )
    return ''
  const n = new N(raw.trim())
  return n.gt(0) && n.lte(max) ? n.toFixed() : ''
}
export function rollLimit(p, mode) {
  if (!p?.roll || p.position.principal === '0' || p.state === 'settling') return '0'
  if (mode === 'reinvest') return N.min(p.position.pending, p.position.available).toFixed()
  return p.state === 'paused' ? '0' : p.personal
}
export function rollBody(p, mode, raw) {
  if (!p?.roll || p.position.principal === '0' || p.state === 'settling' || !rollModel.overview(p))
    return null
  const common = { product: p.product, latest: p.roll.latest, revision: p.revision }
  const amount = earnQuantity(raw, rollLimit(p, mode))
  if (mode === 'reinvest') return amount ? { kind: 'earn_reinvest', ...common, amount } : null
  if (mode !== 'auto') return null
  const enabled = p.roll.state !== 'enabled'
  return enabled && !amount
    ? null
    : { kind: 'earn_auto', ...common, previous: p.roll.id, enabled, limit: enabled ? amount : '0' }
}
export function earnBody(op, p, account, raw, funds) {
  if (!['subscribe', 'redeem', 'collect'].includes(op) || p.state === 'settling') return null
  const body = { kind: 'earn_' + op, product: p.product }
  if (op === 'collect') return positive(p.position.pending) ? body : null
  if (!accounts.includes(account) || (op === 'subscribe' && p.state !== 'open')) return null
  const amount = earnQuantity(raw, earnLimit(p, funds, op, account))
  if (!amount) return null
  if (op === 'subscribe') body.revision = p.revision
  return { ...body, account, amount }
}
export function validEarnReceipt(r, owner) {
  if (
    !owner ||
    r?.owner !== owner ||
    !terms(r) ||
    !rollModel.entry(r) ||
    !sequence(r.seq) ||
    !key(r.id) ||
    !time(r.created) ||
    r.created < r.start ||
    r.through !== Math.min(r.ends, r.created) ||
    (r.state === 'mature') !== r.created >= r.ends ||
    !Object.prototype.hasOwnProperty.call(earnEvents, r.state) ||
    !accounts.includes(r.account) ||
    !positive(r.amount) ||
    ![r.reward, r.principalAfter, r.paidAfter].every(money) ||
    new N(r.reward).gt(r.paidAfter) ||
    (r.reward === '0' ? r.rewardCredit !== null : !sequence(r.rewardCredit))
  )
    return false
  if (r.roll) return new N(r.principalAfter).gte(r.roll.amount)
  if (['reward', 'collect'].includes(r.state))
    return r.reward === r.amount && r.account === 'spot' && !r.debit && !r.credit
  if (r.state === 'subscribe' && new N(r.principalAfter).lt(r.amount)) return false
  if (r.state === 'mature' && (r.account !== 'spot' || r.principalAfter !== '0')) return false
  return sequence(r.debit) && sequence(r.credit) && r.debit !== r.credit
}
export function earnMatches(r, owner, body) {
  if (body?.kind === 'earn_auto')
    return (
      rollModel.rule(r, owner) &&
      ['product', 'revision', 'latest', 'previous', 'enabled', 'limit'].every((k) => r[k] === body[k])
    )
  if (body?.kind === 'earn_reinvest')
    return (
      validEarnReceipt(r, owner) &&
      r.product === body.product &&
      r.state === 'collect' &&
      r.roll?.reason === 'manual' &&
      r.roll.amount === body.amount
    )
  if (r?.roll) return false
  return (
    validEarnReceipt(r, owner) &&
    body?.kind === 'earn_' + r.state &&
    r.product === body.product &&
    (r.state === 'collect' || (body.amount === r.amount && body.account === r.account))
  )
}
export function validEarnHistory(page, owner, filter = {}) {
  return (
    page?.owner === owner &&
    page.scope === 'mine' &&
    Array.isArray(page.items) &&
    page.items.length <= 20 &&
    page.items.every(
      (r, i) =>
        validEarnReceipt(r, owner) &&
        (!filter.id || filter.id === r.id) &&
        (!filter.asset || filter.asset === r.asset) &&
        (!filter.op || filter.op === r.state) &&
        (!(i || filter.before) || new N(i ? page.items[i - 1].seq : filter.before).gt(r.seq))
    ) &&
    (page.next === null ||
      (page.items.length === 20 && sequence(page.next) && page.next === page.items[19].seq))
  )
}
