import Decimal from 'decimal.js'
import { timestamp, validWindow } from './futuresPnl.js'
import { venueSymbols } from './venueMarkets.js'

const D = Decimal.clone({ precision: 60 })
const day = 86400000
const iso = (t) => new Date(t).toISOString().slice(0, 10)
const ms = (d) => Date.parse(d + 'T00:00:00Z')
export const coins = ['USDT', ...venueSymbols.spot, 'XLAN']
export const metrics = { total: '总量', free: '可用 / 持仓', held: '冻结' }
export const accounts = [
  'funding',
  'spot',
  'futures',
  'withdrawal',
  'merchant_bond',
  'earn',
  ...venueSymbols.margin.map((s) => 'margin:' + s)
]
const keys = Object.keys(metrics)
const stamp = (v) => typeof v === 'string' && /^[1-9]\d{0,18}\.[0-9a-f]{64}$/.test(v)
const integer = (v) => Number.isSafeInteger(v) && v >= 0
const amount = (v) => typeof v === 'string' && /^-?(0|[1-9]\d{0,24})(\.\d{0,7}[1-9])?$/.test(v) && v !== '-0'
function validAmounts(v, signed = false) {
  return (
    keys.every((k) => amount(v[k]) && (signed || !v[k].startsWith('-'))) &&
    new D(v.free).plus(v.held).eq(v.total)
  )
}
function matches(r, owner, q) {
  return (
    owner &&
    r?.owner === owner &&
    r.actor === owner &&
    r.scope === 'mine' &&
    r.asset === q.asset &&
    coins.includes(q.asset) &&
    r.wallet === (q.wallet ?? null) &&
    (!q.wallet || accounts.includes(q.wallet)) &&
    r.zone === q.zone &&
    ['UTC', 'UTC+8'].includes(q.zone)
  )
}
export function validDays(r, owner, q) {
  try {
    if (
      !matches(r, owner, q) ||
      !integer(r.asOf) ||
      timestamp(r.asOf, r.zone).slice(0, 10) !== r.today ||
      !validWindow(r.start, r.end, r.today) ||
      !Array.isArray(r.items) ||
      r.items.length !== (ms(r.end) - ms(r.start)) / day + 1 ||
      !Array.isArray(r.wallets) ||
      new Set(r.wallets).size !== r.wallets.length ||
      !r.wallets.every((x) => accounts.includes(x)) ||
      !validAmounts(r.opening)
    )
      return false
    if (q.period) {
      if (
        !['7d', '30d', '90d', 'month'].includes(q.period) ||
        r.end !== r.today ||
        r.start !==
          (q.period === 'month'
            ? r.today.slice(0, 8) + '01'
            : iso(ms(r.today) - (parseInt(q.period, 10) - 1) * day))
      )
        return false
    } else if (q.start !== r.start || q.end !== r.end) return false
    let previous = r.opening
    const pins = new Set()
    for (const [i, x] of r.items.entries()) {
      if (
        x.day !== iso(ms(r.start) + i * day) ||
        !integer(x.count) ||
        !validAmounts(x.balance) ||
        !validAmounts(x.delta, true) ||
        (x.count > 0
          ? !stamp(x.snapshot) || pins.has(x.snapshot)
          : x.snapshot !== null || keys.some((k) => x.delta[k] !== '0')) ||
        keys.some((k) => !new D(previous[k]).plus(x.delta[k]).eq(x.balance[k]))
      )
        return false
      if (x.snapshot) pins.add(x.snapshot)
      previous = x.balance
    }
    return true
  } catch {
    return false
  }
}
export function validDayEntries(r, owner, q, page = 0, count = 0) {
  try {
    if (
      !matches(r, owner, q) ||
      !stamp(q.snapshot) ||
      q.snapshot !== r.snapshot ||
      q.day !== r.day ||
      !Array.isArray(r.items) ||
      !integer(count) ||
      !integer(page) ||
      count <= page * 20 ||
      r.items.length !== Math.min(20, count - page * 20)
    )
      return false
    const cap = q.snapshot.split('.')[0]
    let previous = null
    for (const i of r.items) {
      if (
        typeof i.seq !== 'string' ||
        !/^[1-9]\d{0,18}$/.test(i.seq) ||
        new D(i.seq).gt(cap) ||
        (previous ? new D(i.seq).gte(previous) : !page && i.seq !== cap) ||
        !accounts.includes(i.wallet) ||
        (q.wallet && q.wallet !== i.wallet) ||
        i.asset !== q.asset ||
        !integer(i.created) ||
        timestamp(i.created, r.zone).slice(0, 10) !== q.day ||
        typeof i.reason !== 'string' ||
        typeof i.ref !== 'string' ||
        !['free', 'held'].every((k) => {
          const a = i[k + '_after'],
            d = i[k + '_delta']
          return amount(a) && amount(d) && !a.startsWith('-') && new D(a).gte(d)
        })
      )
        return false
      previous = i.seq
    }
    return (page + 1) * 20 < count ? r.next === previous : r.next === null
  } catch {
    return false
  }
}
export const delta = (after, before) => new D(after).minus(before).toFixed()
export const path = (q, detail = false) =>
  '/wallets/balance-days' +
  (detail ? '/entries' : '') +
  '?' +
  Object.keys(q)
    .map((k) => k + '=' + encodeURIComponent(q[k]))
    .join('&')
// Plot changes relative to the lower bound, preserving one-atom differences
// even for quantities larger than JS's safe integer range.
export function balanceLine(report, metric) {
  const series = [report.opening[metric], ...report.items.map((i) => i.balance[metric])]
  const low = D.min(...series),
    high = D.max(...series),
    span = high.minus(low)
  return {
    low: low.toFixed(),
    high: high.toFixed(),
    values: series.map((v) => (span.isZero() ? 0.5 : new D(v).minus(low).div(span).toNumber()))
  }
}
