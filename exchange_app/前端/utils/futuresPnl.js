import Decimal from 'decimal.js'

const D = Decimal.clone({ precision: 68, rounding: Decimal.ROUND_DOWN })
const DAY = 86400000
const exact = (v) => typeof v === 'string' && /^-?(?:0|[1-9]\d{0,33})(?:\.\d{1,8})?$/.test(v)
const nonnegative = (v) => exact(v) && !v.startsWith('-')
const integer = (n) => Number.isSafeInteger(n) && n >= 0
const seq = (id) => typeof id === 'string' && /^[1-9]\d{0,18}$/.test(id)
const uuid = (id) => typeof id === 'string' && /^[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(id)
const categories = ['commission', 'funding', 'insurance', 'settlement']
const totals = [
  'inflow',
  'outflow',
  'settled',
  'fundingIn',
  'fundingOut',
  'insurance',
  'commission',
  'released',
  'reserved',
  'pnl'
]
const counts = ['incomeCount', 'marginCount', 'transferCount']
export const groups = {
  cash: '收支',
  income: '计入盈亏',
  settlement: '结算',
  commission: '手续费',
  funding: '资金费',
  insurance: '保险赔付',
  transfer: '划转',
  margin: '冻结与释放',
  all: '全部'
}
export const ranges = { month: '本月', '7d': '7 天', '30d': '30 天', '90d': '90 天', custom: '自选' }
export const zoneTitle = (z) => (z === 'UTC' ? 'UTC' : '北京时间')
const dayMs = (s) => Date.parse(s + 'T00:00:00Z')
const iso = (t) => new Date(t).toISOString().slice(0, 10)
function validDate(s) {
  return (
    typeof s === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(s) && Number.isFinite(dayMs(s)) && iso(dayMs(s)) === s
  )
}
export function timestamp(t, zone) {
  return new Date((t + (zone === 'UTC' ? 0 : 28800)) * 1000).toISOString().slice(0, 19).replace('T', ' ')
}
export function validWindow(start, end, today) {
  return (
    validDate(start) &&
    validDate(end) &&
    start >= '1970-01-01' &&
    end >= start &&
    end <= today &&
    dayMs(end) - dayMs(start) < 92 * DAY
  )
}
export function monthRange(s, offset, today) {
  if (!validDate(s) || !validDate(today) || ![-1, 0, 1].includes(offset)) return null
  const [year, month] = s.split('-').map(Number)
  const start = iso(Date.UTC(year, month - 1 + offset, 1))
  const last = iso(Date.UTC(year, month + offset, 0))
  if (start > today || start < '1970-01-01') return null
  return { start, end: last < today ? last : today }
}
export function calendar(r) {
  const start = r.start
  const first = (new Date(dayMs(start)).getUTCDay() + 6) % 7
  const last = iso(Date.UTC(+start.slice(0, 4), +start.slice(5, 7), 0))
  const days = +last.slice(-2)
  return Array.from({ length: Math.ceil((first + days) / 7) * 7 }, (_, i) => {
    const n = i - first + 1,
      row = r.days[n - 1]
    if (n < 1 || n > days) return null
    return { n, row, day: start.slice(0, 8) + String(n).padStart(2, '0') }
  })
}
export function signed(n) {
  return exact(n) && new D(n).gt(0) ? '+' + n : n
}
export function tone(n) {
  return new D(n).isZero() ? '' : n.startsWith('-') ? 'down' : 'up'
}
export function compact(n) {
  const a = new D(n).abs()
  if (a.isZero()) return '0'
  const sign = n.startsWith('-') ? '-' : '+'
  if (a.lt('0.01')) return sign + '<.01'
  for (const [scale, k] of [
    ['1e12', 'T'],
    ['1e9', 'B'],
    ['1e6', 'M'],
    ['1e3', 'K']
  ]) {
    if (a.gte(scale)) return sign + a.div(scale).toSignificantDigits(2).toFixed() + k
  }
  return sign + a.toDecimalPlaces(a.lt(10) ? 2 : a.lt(100) ? 1 : 0, Decimal.ROUND_HALF_UP).toFixed()
}
export function bars(days, key) {
  const peak = D.max(...days.map((d) => d[key]))
  const trough = D.min(...days.map((d) => d[key]))
  const high = D.max(0, peak)
  const low = D.min(0, trough)
  const range = high.minus(low)
  const zero = range.isZero() ? 50 : low.abs().times(100).div(range).toNumber()
  return {
    zero,
    high: peak.toFixed(),
    low: trough.toFixed(),
    points: days.map((d) => {
      const a = new D(d[key])
      const height = a.isZero() ? 0 : Math.max(0.8, a.abs().times(100).div(range).toNumber())
      return { d, bottom: Math.max(0, a.isNegative() ? zero - height : zero), height, tone: tone(d[key]) }
    })
  }
}
function validNumbers(v) {
  if (
    !v ||
    ![
      'opening',
      'closing',
      'free',
      'held',
      'inflow',
      'outflow',
      'fundingIn',
      'fundingOut',
      'insurance',
      'commission',
      'released',
      'reserved'
    ].every((k) => nonnegative(v[k])) ||
    !counts.every((k) => integer(v[k])) ||
    !['settled', 'pnl', 'netTransfer'].every((k) => exact(v[k]))
  )
    return false
  const basis = new D(v.opening).plus(v.inflow)
  const pnl = new D(v.pnl)
  return (
    new D(v.free).plus(v.held).eq(v.closing) &&
    new D(v.inflow).minus(v.outflow).eq(v.netTransfer) &&
    new D(v.closing).minus(v.opening).minus(v.netTransfer).eq(pnl) &&
    new D(v.settled).plus(v.fundingIn).minus(v.fundingOut).plus(v.insurance).minus(v.commission).eq(pnl) &&
    (basis.isZero()
      ? v.returnPct === null
      : exact(v.returnPct) && pnl.mul(100).div(basis).toDecimalPlaces(8).eq(v.returnPct))
  )
}
export function validReport(r, owner, q) {
  if (
    !owner ||
    r?.owner !== owner ||
    r.asset !== q.asset ||
    r.zone !== q.zone ||
    !['USDT', 'BNB'].includes(r.asset) ||
    !['UTC+8', 'UTC'].includes(r.zone) ||
    !integer(r.at) ||
    r.at > 253402243199 ||
    timestamp(r.at, r.zone).slice(0, 10) !== r.today ||
    !validWindow(r.start, r.end, r.today) ||
    !Array.isArray(r.days) ||
    r.days.length !== 1 + (dayMs(r.end) - dayMs(r.start)) / DAY ||
    !validNumbers(r.totals)
  )
    return false
  if (q.period) {
    if (
      r.end !== r.today ||
      (q.period === 'month'
        ? r.start !== r.today.slice(0, 8) + '01'
        : !['7d', '30d', '90d'].includes(q.period) || r.days.length !== parseInt(q.period, 10))
    )
      return false
  } else if (q.start !== r.start || q.end !== r.end) return false
  let running = new D(0),
    cash = r.totals.opening,
    profit = 0,
    loss = 0,
    active = 0
  const sum = Object.fromEntries([...totals, ...counts].map((k) => [k, new D(0)]))
  for (const [i, d] of r.days.entries()) {
    if (
      !validNumbers(d) ||
      d.day !== iso(dayMs(r.start) + i * DAY) ||
      d.opening !== cash ||
      !exact(d.cumulative)
    )
      return false
    cash = d.closing
    running = running.plus(d.pnl)
    if (!running.eq(d.cumulative)) return false
    if (d.incomeCount > 0) active++
    if (tone(d.pnl) === 'up') profit++
    if (tone(d.pnl) === 'down') loss++
    if (
      counts.some((k) => d[k] > 0) ? !/^[1-9]\d{0,18}\.[a-f0-9]{64}$/.test(d.snapshot) : d.snapshot !== null
    )
      return false
    for (const key of Object.keys(sum)) sum[key] = sum[key].plus(d[key])
  }
  const last = r.days[r.days.length - 1]
  return (
    cash === r.totals.closing &&
    last.free === r.totals.free &&
    last.held === r.totals.held &&
    profit === r.profitDays &&
    loss === r.lossDays &&
    active === r.activeDays &&
    r.flatDays === r.days.length - loss - profit &&
    Object.keys(sum).every((k) => sum[k].eq(r.totals[k]))
  )
}
export function validEntries(r, owner, q) {
  if (
    !owner ||
    r?.owner !== owner ||
    !['asset', 'day', 'zone', 'snapshot', 'category'].every((k) => r[k] === q[k]) ||
    !Array.isArray(r.items) ||
    r.items.length > 50
  )
    return false
  let prior = q.before
  const high = q.snapshot.split('.')[0]
  for (const v of r.items) {
    if (
      !seq(v?.seq) ||
      new D(v.seq).gt(high) ||
      (prior && !new D(v.seq).lt(prior)) ||
      !integer(v.created) ||
      v.created > 253402243199 ||
      timestamp(v.created, q.zone).slice(0, 10) !== q.day ||
      ![v.amount, v.freeDelta, v.heldDelta].every(exact) ||
      ![v.free, v.held].every(nonnegative) ||
      !new D(v.freeDelta).plus(v.heldDelta).eq(v.amount) ||
      ![...categories, 'transfer', 'margin'].includes(v.category) ||
      typeof v.ref !== 'string' ||
      !v.ref ||
      typeof v.reason !== 'string' ||
      !v.reason ||
      (v.category === 'margin') !== new D(v.amount).isZero() ||
      (v.category === 'transfer' && !uuid(v.ref)) ||
      (v.order !== null && (!uuid(v.order) || !['BTC', 'ETH', 'BNB', 'SOL'].includes(v.symbol))) ||
      (v.liquidation !== null && !uuid(v.liquidation))
    )
      return false
    if (
      q.category !== 'all' &&
      q.category !== v.category &&
      !(q.category === 'income' && categories.includes(v.category)) &&
      !(q.category === 'cash' && v.category !== 'margin')
    )
      return false
    prior = v.seq
  }
  return r.next === null || (r.items.length > 0 && r.next === prior)
}
export function url(path, q) {
  return (
    '/positions/pnl' +
    path +
    '?' +
    Object.keys(q)
      .map((k) => k + '=' + encodeURIComponent(q[k]))
      .join('&')
  )
}
