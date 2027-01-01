// All amounts and remainders are checked in ledger units on both clients.
export const periods = [7, 30, 90]
export const dayMarkets = ['BTC', 'ETH', 'BNB', 'SOL']
export const zoneNames = { Beijing: '北京时间', UTC: 'UTC' }
const second = 86400
const den = 365 * second * 100
const offset = (z) => (z === 'Beijing' ? 28800 : 0)
export const localDay = (t, z) => new Date((t + offset(z)) * 1000).toISOString().slice(0, 10)
export function timeLabel(t, z) {
  return new Date((t + offset(z)) * 1000).toISOString().slice(0, 19).replace('T', ' ')
}
export const elapsedLabel = (s) =>
  [Math.floor(s / 3600), Math.floor(s / 60) % 60, s % 60].map((n) => String(n).padStart(2, '0')).join(':')
export const dailyNote =
  '产生按本金实际占用秒数计算。借还时入账，实付按还款时间统计。跨日保留不足八位小数的余数，还清后清零。'
export const dailyFields = [
  ['accrued', '当日产生'],
  ['booked', '借还入账'],
  ['paid', '实付利息'],
  ['borrowed', '借入本金'],
  ['repaid', '归还本金']
]
export function dayQuery(f, base, focus, after, admin = false) {
  const q = { symbol: f.symbol, asset: f.asset, zone: f.zone, days: f.days }
  if (f.end) q.end = f.end
  if (admin) Object.assign(q, { scope: 'platform', uid: f.owner })
  if (focus) Object.assign(q, { focus, snapshot: base.snapshot, end: base.scope.end })
  if (after) q.after = after
  return (
    '/margin/interest/days?' +
    Object.entries(q)
      .map(([k, v]) => k + '=' + encodeURIComponent(v))
      .join('&')
  )
}
const whole = (v) => Number.isSafeInteger(v) && v >= 0
const instant = (v) => whole(v) && v > 0
const seq = (s) => typeof s === 'string' && /^[1-9]\d{0,18}$/.test(s)
const id = (s) =>
  typeof s === 'string' && /^(?:[a-f0-9]{32}|[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12})$/.test(s)
const earlier = (a, b) => a.length < b.length || (a.length === b.length && a < b)
const cash = (s) => typeof s === 'string' && /^(0|[1-9]\d{0,30})(?:\.\d{0,7}[1-9])?$/.test(s)
const validCarry = (n) => whole(n) && n < den
const sameBalance = (a, b) => ['principal', 'due', 'pending', 'carry'].every((k) => a[k] === b[k])
const sumKeys = dailyFields.map(([k]) => k)
const midnight = (d, z) => Date.parse(d + 'T00:00:00Z') / 1000 - offset(z)
const calendar = (d, z) =>
  typeof d === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(d) && localDay(midnight(d, z), z) === d
const safe =
  (fn) =>
  (...args) => {
    try {
      return fn(...args) === true
    } catch {
      return false
    }
  }
export function interestDays(Decimal) {
  const int = (v) => (Decimal ? new Decimal(v) : BigInt(v))
  const plus = (a, b) => (Decimal ? a.plus(b) : a + b)
  const minus = (a, b) => (Decimal ? a.minus(b) : a - b)
  const mul = (a, b) => (Decimal ? a.times(b) : a * b)
  const eq = (a, b) => (Decimal ? a.eq(b) : a === b)
  const lte = (a, b) => (Decimal ? a.lte(b) : a <= b)
  const zero = int(0),
    denom = int(den)
  function units(s) {
    if (!cash(s)) throw Error('金额格式需要核对')
    const [w, f = ''] = s.split('.')
    return int(w + f.padEnd(8, '0'))
  }
  function balance(b) {
    return (
      validCarry(b.carry) &&
      cash(b.principal) &&
      lte(units(b.pending), units(b.due)) &&
      (b.principal !== '0' || b.due !== '0' || b.carry === 0)
    )
  }
  function accrue(amount, duration, carry, expected, remainder) {
    const n = plus(mul(units(amount), int(duration * 6)), int(carry))
    const change = minus(n, mul(units(expected), denom))
    return lte(zero, change) && !lte(denom, change) && (remainder == null || eq(change, int(remainder)))
  }
  function validDay(r, s) {
    const a = r.open,
      b = r.close
    if (
      !balance(a) ||
      !balance(b) ||
      !whole(r.seconds) ||
      !whole(r.count) ||
      r.seconds > r.until - r.from ||
      !sumKeys.every((k) => cash(r[k]))
    )
      return false
    const equals = (k, into, out) => eq(plus(units(a[k]), units(r[into])), plus(units(b[k]), units(r[out])))
    if (
      !equals('principal', 'borrowed', 'repaid') ||
      !equals('due', 'accrued', 'paid') ||
      !equals('pending', 'accrued', 'booked')
    )
      return false
    if (
      !r.count &&
      (!['paid', 'booked', 'repaid', 'borrowed'].every((k) => r[k] === '0') ||
        r.seconds !== (a.principal === '0' ? 0 : r.until - r.from) ||
        !accrue(a.principal, r.until - r.from, a.carry, r.accrued, b.carry))
    )
      return false
    return r.until <= s.asOf
  }
  function validBase(r, f) {
    const s = r.scope,
      z = s.zone
    if (
      !f.owner ||
      !['owner', 'symbol', 'asset', 'zone', 'days'].every((k) => s[k] === f[k]) ||
      !dayMarkets.includes(s.symbol) ||
      ![s.symbol, 'USDT'].includes(s.asset) ||
      !['Beijing', 'UTC'].includes(z) ||
      !instant(s.days) ||
      s.days > 90 ||
      !instant(s.asOf) ||
      r.annualPercent !== 6 ||
      !calendar(s.start, z) ||
      !calendar(s.end, z) ||
      s.end !== (f.end || localDay(s.asOf, z)) ||
      s.end > localDay(s.asOf, z) ||
      midnight(s.end, z) - midnight(s.start, z) !== (s.days - 1) * second ||
      !(r.since === null || (instant(r.since) && r.since <= s.asOf)) ||
      typeof r.snapshot !== 'string' ||
      !new RegExp('^' + s.asOf + '[.][0-9a-f]{64}$').test(r.snapshot) ||
      !Array.isArray(r.rows) ||
      !Array.isArray(r.items) ||
      r.items.length ||
      r.next !== null ||
      r.after !== null ||
      r.focus !== null
    )
      return false
    const t = r.totals
    for (let i = 0; i < s.days; i++) {
      const start = midnight(s.end, z) - i * second
      if (r.since !== null && start + second <= r.since) return r.rows.length === i && totals()
      const d = r.rows[i]
      if (
        d.from !== Math.max(start, r.since || 0) ||
        d.until !== Math.min(s.asOf, start + second) ||
        d.date !== localDay(start, z) ||
        !validDay(d, s) ||
        (i && !sameBalance(d.close, r.rows[i - 1].open))
      )
        return false
    }
    return r.rows.length === s.days && totals()
    function totals() {
      return (
        ['count', 'seconds'].every((k) => whole(t[k]) && r.rows.reduce((n, v) => n + v[k], 0) === t[k]) &&
        sumKeys.every((k) =>
          eq(
            units(t[k]),
            r.rows.reduce((n, v) => plus(n, units(v[k])), zero)
          )
        )
      )
    }
  }
  function validDetail(r, base, date, previous = []) {
    const a = base.rows.find((d) => d.date === date),
      d = r.rows[0]
    if (
      !a ||
      r.focus !== date ||
      r.rows.length !== 1 ||
      r.annualPercent !== base.annualPercent ||
      r.since !== base.since ||
      r.snapshot !== base.snapshot ||
      !Object.keys(base.scope).every((k) => base.scope[k] === r.scope[k]) ||
      !['date', 'from', 'until', 'count', 'seconds', ...sumKeys].every((k) => a[k] === d[k]) ||
      !sameBalance(a.open, d.open) ||
      !sameBalance(a.close, d.close) ||
      ![...sumKeys, 'count', 'seconds'].every((k) => r.totals[k] === a[k]) ||
      !Array.isArray(r.items) ||
      r.items.length > 20 ||
      r.after !== (previous.length ? previous[previous.length - 1].seq : null)
    )
      return false
    const list = [...previous, ...r.items]
    if (
      list.length > a.count ||
      (list.length < a.count
        ? r.items.length !== 20 || r.next !== list[list.length - 1].seq
        : r.next !== null)
    )
      return false
    let at = a.from,
      b = a.open,
      last = null,
      seconds = 0
    let borrowed = zero,
      repaid = zero,
      paid = zero,
      booked = zero,
      accrued = zero
    for (const x of list) {
      if (
        !id(x.id) ||
        !seq(x.seq) ||
        (last && !earlier(last, x.seq)) ||
        !['borrow', 'repay'].includes(x.action) ||
        !instant(x.created) ||
        !instant(x.at) ||
        x.from !== at ||
        x.at < at ||
        x.at > d.until ||
        localDay(x.at, r.scope.zone) !== date ||
        x.carryIn !== b.carry ||
        x.principal !== b.principal ||
        !balance(x.balance) ||
        x.balance.pending !== '0' ||
        !accrue(
          x.principal,
          x.at - at,
          b.carry,
          x.accrued,
          x.balance.principal === '0' && x.balance.due === '0' ? null : x.balance.carry
        ) ||
        !eq(plus(units(b.pending), units(x.accrued)), units(x.booked)) ||
        !eq(plus(units(b.due), units(x.accrued)), plus(units(x.paid), units(x.balance.due)))
      )
        return false
      if (x.action === 'borrow') {
        if (
          x.change === '0' ||
          x.paid !== '0' ||
          !eq(plus(units(b.principal), units(x.change)), units(x.balance.principal))
        )
          return false
        borrowed = plus(borrowed, units(x.change))
      } else {
        if (x.change !== '0' && (!x.change.startsWith('-') || x.change === '-0' || x.balance.due !== '0'))
          return false
        const part = units(x.change === '0' ? '0' : x.change.slice(1))
        if (
          (x.change === '0' && x.paid === '0') ||
          !eq(units(b.principal), plus(part, units(x.balance.principal)))
        )
          return false
        repaid = plus(repaid, part)
      }
      if (b.principal !== '0') seconds += x.at - at
      accrued = plus(accrued, units(x.accrued))
      paid = plus(paid, units(x.paid))
      booked = plus(booked, units(x.booked))
      b = x.balance
      at = x.at
      last = x.seq
    }
    if (r.next)
      return (
        seconds <= a.seconds &&
        Object.entries({ borrowed, repaid, paid, booked, accrued }).every(([k, v]) => lte(v, units(a[k])))
      )
    if (b.principal !== '0') seconds += d.until - at
    const tail = d.tail
    accrued = plus(accrued, units(tail.accrued))
    return (
      seconds === a.seconds &&
      tail.from === at &&
      tail.carryIn === b.carry &&
      b.principal === d.close.principal &&
      accrue(b.principal, d.until - at, b.carry, tail.accrued, d.close.carry) &&
      eq(plus(units(b.due), units(tail.accrued)), units(d.close.due)) &&
      eq(plus(units(b.pending), units(tail.accrued)), units(d.close.pending)) &&
      Object.entries({ borrowed, repaid, paid, booked, accrued }).every(([k, v]) => eq(v, units(a[k])))
    )
  }
  return { valid: safe(validBase), detail: safe(validDetail) }
}
