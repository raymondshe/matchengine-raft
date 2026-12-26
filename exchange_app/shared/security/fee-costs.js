// Decimal in uni-app, native BigInt in the desk. Keep the receipt's 8-place
// amounts in integer units and never mix the currencies of different fills.
export const feeMarkets = { all: '全部', spot: '现货', margin: '逐仓', perp: '永续' }
export const feeSymbols = ['all', 'BTC', 'ETH', 'BNB', 'SOL']
export const feeAssets = ['all', 'USDT', 'BNB', 'BTC', 'ETH', 'SOL']
export const costPeriods = [1, 7, 30, 90]
export const feeNotes =
  '按成交时点统计有扣费或减免的成交。净支出为实付扣除 XLAN、VIP 和本人好友返费。BNB 抵扣按实际扣币计入，逐仓待结算另列。'
export const feeOrderLabel = (r) =>
  feeMarkets[r.market] +
  ' · ' +
  (r.market === 'perp'
    ? r.intent === 'close'
      ? r.side === 'buy'
        ? '平空'
        : '平多'
      : r.side === 'buy'
        ? '开多'
        : '开空'
    : r.side === 'buy'
      ? '买入'
      : '卖出') +
  ' · ' +
  (r.role === 'maker' ? '挂单' : '吃单')
const uid = (s) => typeof s === 'string' && s.length > 0 && s.length <= 96
const uuid = (s) => typeof s === 'string' && /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(s)
const serial = (s) => typeof s === 'string' && /^[1-9]\d{0,18}$/.test(s)
const positive = (n) => Number.isSafeInteger(n) && n > 0
const money = (s) => typeof s === 'string' && /^(0|[1-9]\d{0,30})(?:\.\d{0,7}[1-9])?$/.test(s)
const markets = (k) => Object.prototype.hasOwnProperty.call(feeMarkets, k)
const cashKeys = ['paid', 'waived', 'xlanRefund', 'vipRefund', 'friendRefund']
const cursor = (s) =>
  typeof s === 'string' && /^\d{1,19}\.\d{1,19}\.\d{1,19}\.(?:buy|sell)\.[a-f0-9]{64}$/.test(s)
export function feeQuery(filters, before, administrator = false) {
  const query = { market: filters.market, symbol: filters.symbol, asset: filters.asset }
  if (filters.order) query.order = filters.order
  else {
    query.days = filters.days
    if (filters.end) query.end = filters.end
  }
  if (administrator) Object.assign(query, { scope: 'platform', uid: filters.owner })
  if (before) query.before = before
  return (
    '/fees/costs?' +
    Object.entries(query)
      .map(([k, v]) => k + '=' + encodeURIComponent(v))
      .join('&')
  )
}
export function initialFees(owner, order = null) {
  return { owner, order: order || null, days: 30, end: '', market: 'all', symbol: 'all', asset: 'all' }
}
export function feeCostModel(Decimal) {
  const int = (v) => (Decimal ? new Decimal(v) : BigInt(v))
  const plus = (a, b) => (Decimal ? a.plus(b) : a + b)
  const sub = (a, b) => (Decimal ? a.minus(b) : a - b)
  const mul = (a, b) => (Decimal ? a.times(b) : a * b)
  const div = (a, b) => (Decimal ? a.dividedToIntegerBy(b) : a / b)
  const eq = (a, b) => (Decimal ? a.eq(b) : a === b)
  const zero = int(0),
    scale = int(100000000),
    den = int(1000000)
  const atoms = (s) => {
    if (!money(s)) throw Error('手续费金额格式不正确')
    const [w, f = ''] = s.split('.')
    return int(w + f.padEnd(8, '0'))
  }
  const text = (n) => {
    const s = n.toString().padStart(9, '0')
    const f = s.slice(-8).replace(/0+$/, '')
    return s.slice(0, -8) + (f ? '.' + f : '')
  }
  const refunded = (r) => plus(plus(atoms(r.xlanRefund), atoms(r.vipRefund)), atoms(r.friendRefund))
  const net = (r) => eq(atoms(r.net), sub(atoms(r.paid), refunded(r)))
  function proof(summary) {
    if (summary == null) return []
    if (!validSummary(summary, { asset: 'all' }) || !summary.currencies.length)
      return [['本单费用', '金额待核对']]
    const lines = []
    for (const r of summary.currencies) {
      if (r.pending) lines.push(['待结算暂扣', r.provisional + ' ' + r.asset + '（' + r.pending + ' 笔）'])
      if (r.count === r.pending) continue
      const returned = [
        ['XLAN 抵扣', r.xlanRefund],
        ['VIP', r.vipRefund],
        ['好友', r.friendRefund]
      ]
        .filter(([, v]) => v !== '0')
        .map(([k, v]) => k + '返还 ' + v + ' ' + r.asset)
      if (returned.length) lines.push(['返还明细', returned.join(' · ')])
      lines.push(['已结算净支出', r.net + ' ' + r.asset])
    }
    if (summary.earned !== '0') lines.push(['本单获得', summary.earned + ' XLAN'])
    if (summary.spent !== '0') lines.push(['抵扣销毁', summary.spent + ' XLAN'])
    return lines
  }
  const id = (k) => k === null || uuid(k)
  const asset = (k) => feeAssets.includes(k) && k !== 'all'
  function validSummary(g, f) {
    const seen = new Set()
    if (!g || !money(g.earned) || !money(g.spent) || !Array.isArray(g.currencies) || g.currencies.length > 5)
      return false
    for (const r of g.currencies) {
      if (
        !r ||
        !asset(r.asset) ||
        seen.has(r.asset) ||
        (f.asset !== 'all' && r.asset !== f.asset) ||
        !positive(r.count) ||
        !Number.isSafeInteger(r.pending) ||
        r.pending < 0 ||
        r.pending > r.count ||
        ![...cashKeys, 'net', 'makerNet', 'takerNet', 'provisional'].every((k) => money(r[k])) ||
        (r.provisional === '0') !== (r.pending === 0) ||
        (r.pending === r.count && cashKeys.some((k) => r[k] !== '0')) ||
        !eq(plus(atoms(r.makerNet), atoms(r.takerNet)), atoms(r.net)) ||
        !net(r)
      )
        return false
      seen.add(r.asset)
    }
    return true
  }
  function validLine(r, f) {
    if (
      !r ||
      !uuid(r.order) ||
      !serial(r.fill) ||
      !serial(r.revision) ||
      !positive(r.atMs) ||
      !['maker', 'taker'].includes(r.role) ||
      !markets(r.market) ||
      r.market === 'all' ||
      !['buy', 'sell'].includes(r.side) ||
      !['open', 'close'].includes(r.intent) ||
      (r.market !== 'perp' && r.intent === 'close') ||
      !feeSymbols.includes(r.symbol) ||
      r.symbol === 'all' ||
      !asset(r.asset) ||
      !['market', 'symbol', 'asset'].every((k) => f[k] === 'all' || r[k] === f[k]) ||
      (f.order && f.order !== r.order) ||
      !Number.isSafeInteger(r.carryIn) ||
      r.carryIn < 0 ||
      r.carryIn >= 1e6 ||
      !Number.isSafeInteger(r.ratePpm) ||
      r.ratePpm < 0 ||
      r.ratePpm > 1e6 ||
      !['quantity', 'price', 'standardFee'].every((k) => money(r[k]) && r[k] !== '0') ||
      !cashKeys.every((k) => money(r[k])) ||
      ![null, 'standard', 'pending', 'applied'].includes(r.bnbState) ||
      r.pending !== (r.bnbState === 'pending') ||
      ![r.xlanId, r.vipId, r.inviteId].every(id) ||
      typeof r.xlanDelta !== 'string' ||
      !money(r.xlanDelta.replace(/^-/, '')) ||
      r.xlanDelta === '-0' ||
      r.xlanDelta.startsWith('-') !== (r.xlanRefund !== '0') ||
      (!r.xlanId && r.xlanDelta !== '0') ||
      (!r.vipId && r.vipRefund !== '0') ||
      (!r.inviteId && r.friendRefund !== '0') ||
      (r.bnbState && r.xlanDelta !== '0')
    )
      return false
    const buy = r.market !== 'perp' && r.side === 'buy'
    const basis = buy ? atoms(r.quantity) : div(mul(atoms(r.quantity), atoms(r.price)), scale)
    if (
      r.standardAsset !== (buy ? r.symbol : 'USDT') ||
      !eq(div(plus(mul(basis, int(r.ratePpm)), int(r.carryIn)), den), atoms(r.standardFee))
    )
      return false
    if (r.bnbState === 'applied') {
      if (r.asset !== 'BNB' || r.paid === '0' || r.waived !== '0') return false
    } else if (r.asset !== r.standardAsset || !eq(plus(atoms(r.paid), atoms(r.waived)), atoms(r.standardFee)))
      return false
    return r.pending
      ? r.market === 'margin' && r.waived === '0' && r.net === null && eq(refunded(r), zero)
      : money(r.net) && net(r)
  }
  function matches(g, items, partial) {
    // Single-page totals reconcile exactly. On a longer statement, each page
    // must fit the known counts, charges, benefits and net amounts.
    const fits = (a, b) => (partial ? (Decimal ? a.lte(b) : a <= b) : eq(a, b))
    let earned = zero,
      spent = zero
    for (const r of items) {
      if (r.xlanDelta.startsWith('-')) spent = plus(spent, atoms(r.xlanDelta.slice(1)))
      else earned = plus(earned, atoms(r.xlanDelta))
    }
    return (
      fits(earned, atoms(g.earned)) &&
      fits(spent, atoms(g.spent)) &&
      g.currencies.every((c) => {
        const list = items.filter((r) => r.asset === c.asset)
        const closed = list.filter((r) => !r.pending),
          open = list.filter((r) => r.pending)
        const sum = (rows, k) => rows.reduce((a, r) => plus(a, atoms(r[k])), zero)
        return (
          (partial
            ? c.count - c.pending >= closed.length && c.pending >= open.length
            : c.count === list.length && c.pending === open.length) &&
          fits(sum(open, 'paid'), atoms(c.provisional)) &&
          cashKeys.every((k) => fits(sum(closed, k), atoms(c[k]))) &&
          ['maker', 'taker'].every((role) =>
            fits(
              sum(
                closed.filter((r) => r.role === role),
                'net'
              ),
              atoms(c[role + 'Net'])
            )
          )
        )
      })
    )
  }
  function page(r, f, before, summary) {
    const a = r?.filters,
      b = a?.period
    if (
      !a ||
      !uid(f.owner) ||
      !['owner', 'market', 'order', 'symbol', 'asset'].every((k) => a[k] === f[k]) ||
      !markets(a.market) ||
      !feeSymbols.includes(a.symbol) ||
      !feeAssets.includes(a.asset) ||
      !Array.isArray(r.items) ||
      r.items.length > 20 ||
      (r.next !== null && (!cursor(r.next) || r.items.length !== 20))
    )
      return false
    let start, end
    if (a.order) {
      if (!uuid(a.order) || b !== null) return false
    } else {
      if (
        b?.days !== f.days ||
        !positive(b.days) ||
        b.days > 90 ||
        (f.end && b.end !== f.end) ||
        ![b.start, b.end].every((s) => typeof s === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(s))
      )
        return false
      start = Date.parse(b.start + 'T00:00:00+08:00')
      end = Date.parse(b.end + 'T00:00:00+08:00') + 86400000
      if (
        end - start !== b.days * 86400000 ||
        [b.start, b.end].some((s) => new Date(s + 'T00:00:00Z').toISOString().slice(0, 10) !== s)
      )
        return false
    }
    if (before && (!cursor(before) || r.summary !== null)) return false
    const g = before ? summary : r.summary
    if (!validSummary(g, f)) return false
    let last = before ? before.split('.') : null
    const earlier = (x, y) => x.length < y.length || (x.length === y.length && x < y)
    for (const item of r.items) {
      if (
        !validLine(item, f) ||
        (!a.order && (item.atMs < start || item.atMs >= end)) ||
        !g.currencies.some((c) => c.asset === item.asset)
      )
        return false
      const at = String(Math.floor(item.atMs / 1000))
      if (
        last &&
        !(
          earlier(at, last[1]) ||
          (at === last[1] && (earlier(item.fill, last[2]) || (item.fill === last[2] && item.side < last[3])))
        )
      )
        return false
      last = ['', at, item.fill, item.side]
    }
    if (
      r.next &&
      (r.next.split('.').slice(1, 4).join('.') !== last.slice(1).join('.') ||
        (before && before.split('.')[0] !== r.next.split('.')[0]))
    )
      return false
    const count = g.currencies.reduce((n, c) => n + c.count, 0)
    if (before || r.next)
      return (
        r.items.length > 0 &&
        count >= r.items.length + (before ? 20 : 0) + (r.next ? 1 : 0) &&
        matches(g, r.items, true)
      )
    return count === r.items.length && matches(g, r.items, false)
  }
  return {
    valid: (...args) => {
      try {
        return page(...args) === true
      } catch {
        return false
      }
    },
    proof,
    refund: (r) => text(refunded(r))
  }
}
