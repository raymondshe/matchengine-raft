export const exposureMarkets = ['BTC', 'ETH', 'BNB', 'SOL']
export const exposureSide = { long: '多仓', short: '空仓' }
export const exposureFilters = {
  all: '全部',
  watch: '预警及触线',
  critical: '本人触线',
  paired: '对手触线',
  locked: '挂单占用'
}
export const exposureLevel = { normal: '正常', warning: '预警', critical: '触及维持线' }
export const exposureRules = [
  '按逐仓合约分别计算，同一交易对的多空分开展示。开仓均价按数量加权。总名义价值累加所有方向，净敞口按多仓减空仓计算。',
  '浮动盈亏逐笔受双方保证金限制。风险权益按原始价差计算，可能为负。维持保证金率以维持保证金除以风险权益，向上取到两位小数。',
  '预警与本人触线分开计数，筛选「预警及触线」可同时查看两者。任一方触线都可能导致配对仓位结算。试算不预测自动追加、实际成交、手续费或后续资金费。',
  '试算只替换标记价，单币指定价格时其他币种保持本次报价。缺价的持仓不估算，合计暂时隐藏。明细沿用同一快照，变动后请刷新。所有操作按实时持仓重新核对。'
]
export const exposureSigned = (v) => (v == null ? '—' : v === '0' || v.startsWith('-') ? v : '+' + v)
export const exposureName = (g) => g.symbol + '/USDT · ' + exposureSide[g.side]
export const exposureLeverage = (g) =>
  Object.entries(g.leverages)
    .map(([n, c]) => (n === '0' ? '历史仓' : n + '×') + ' ' + c + ' 笔')
    .join(' · ')
export const exposureWhen = (t) => new Date(t + 28800000).toISOString().slice(11, 19)
export const exposureLabel = (s) =>
  s === null
    ? '当前标记价'
    : s.kind === 'price'
      ? s.symbol + ' 假设 ' + s.price + ' USDT'
      : '全部持仓 ' + (s.bps > 0 ? '+' : '') + s.bps / 100 + '%'
const symbols = exposureMarkets
const validSymbol = (s) => symbols.includes(s)
const own = (v, k) => typeof k === 'string' && Object.prototype.hasOwnProperty.call(v, k)
const money = (x) =>
  typeof x === 'string' && /^-?(?:0|[1-9]\d{0,30})(?:\.\d{0,7}[1-9])?$/.test(x) && x !== '-0'
const nonnegative = (x) => money(x) && !x.startsWith('-')
const positive = (x) => nonnegative(x) && x !== '0'
const count = (x) => Number.isSafeInteger(x) && x >= 0
const time = (x) => count(x) && x > 0 && x < 8000000000000
const check = (b) => {
  if (!b) throw Error('合约风险数据不符')
}
export function exposureInput(mode, text, symbol) {
  const raw = String(text ?? '').trim()
  if (mode === 'current') return null
  if (mode === 'move') {
    if (!/^[+-]?(?:\d{1,3})(?:\.\d{1,2})?$/.test(raw)) throw Error('请输入涨跌百分比，最多两位小数')
    const bps = Math.round(Number(raw) * 100)
    if (bps < -9999 || bps > 10000 || !bps) throw Error('请输入 -99.99% 至 +100% 的非零变动')
    return { kind: 'move', bps }
  }
  if (mode !== 'price' || !validSymbol(symbol) || !/^\d{1,10}(?:\.\d{1,8})?$/.test(raw))
    throw Error('请输入正数标记价，最多八位小数')
  const [w, f = ''] = raw.split('.'),
    price = (String(Number(w)) + '.' + f).replace(/0+$/, '').replace(/\.$/, '')
  if (!positive(price) || Number(w) > 1000000000 || (Number(w) === 1000000000 && price.includes('.')))
    throw Error('请核对假设标记价')
  return { kind: 'price', price, symbol }
}
function equalScenario(a, b) {
  if (a === null) return b === null
  if (!a || !b || a.kind !== b.kind) return false
  if (a.kind === 'price')
    return positive(a.price) && validSymbol(a.symbol) && a.symbol === b.symbol && a.price === b.price
  return (
    a.kind === 'move' &&
    Number.isInteger(a.bps) &&
    a.bps !== 0 &&
    a.bps >= -9999 &&
    a.bps <= 10000 &&
    a.bps === b.bps
  )
}
export function exposureBody(scenario, detail = null, snapshot = null, uid = null) {
  const q = { scenario, detail, snapshot }
  if (uid) Object.assign(q, { scope: 'platform', uid })
  return q
}
export function exposureModel(D) {
  const num = (v) => (D ? new D(v) : BigInt(v))
  const atom = (v) => {
    check(money(v))
    const [a, b = ''] = v.split('.')
    return num(a + b.padEnd(8, '0'))
  }
  const le = (a, b) => (D ? a.lte(b) : a <= b)
  const eq = (a, b) => (D ? a.eq(b) : a === b)
  const add = (a, b) => (D ? a.plus(b) : a + b)
  const sub = (a, b) => (D ? a.minus(b) : a - b)
  const mul = (a, b) => (D ? a.times(b) : a * b)
  const div = (a, b) => (D ? a.divToInt(b) : a / b)
  const zero = num(0),
    one = num(1),
    scale = num(100000000)
  const total = (rows, key) => rows.reduce((sum, r) => add(sum, atom(r[key])), zero)
  function expectedPrice(s, mark, symbol) {
    if (!s || !mark) return null
    if (s.kind === 'price') return atom(s.symbol === symbol ? s.price : mark)
    return div(mul(atom(mark), num(10000 + s.bps)), num(10000))
  }
  function base(r, sign) {
    check(
      positive(r.quantity) &&
        nonnegative(r.margin) &&
        positive(r.entry) &&
        nonnegative(r.available) &&
        nonnegative(r.locked)
    )
    check(eq(atom(r.quantity), add(atom(r.available), atom(r.locked))) && own(exposureSide, r.side))
    if (sign) check(validSymbol(r.symbol))
  }
  function metric(r, k, price) {
    const m = r[k]
    if (price === null) {
      check(m === null)
      return
    }
    check(
      m.price === price &&
        positive(price) &&
        money(m.equity) &&
        money(m.pnl) &&
        nonnegative(m.notional) &&
        nonnegative(m.maintenance)
    )
    const nominal = div(mul(atom(r.quantity), atom(price)), scale),
      minimum = div(nominal, num(200))
    const delta = r.side === 'long' ? sub(atom(price), atom(r.entry)) : sub(atom(r.entry), atom(price))
    const pnl = div(mul(delta, atom(r.quantity)), scale),
      margin = atom(r.margin),
      equity = add(margin, pnl)
    check(eq(atom(m.equity), equity) && eq(nominal, atom(m.notional)) && eq(minimum, atom(m.maintenance)))
    check(
      m.level ===
        (le(equity, minimum) ? 'critical' : le(equity, div(nominal, num(100))) ? 'warning' : 'normal') &&
        typeof m.paired === 'boolean'
    )
    if (le(equity, zero)) check(m.ratio === null)
    else {
      const bps = div(add(mul(minimum, num(10000)), sub(equity, one)), equity)
      check(
        typeof m.ratio === 'string' &&
          /^\d{1,35}\.\d\d$/.test(m.ratio) &&
          eq(num(m.ratio.replace('.', '')), bps)
      )
    }
    const value = atom(m.pnl)
    if (le(pnl, zero)) check(eq(value, le(equity, zero) ? sub(zero, margin) : pnl))
    else check(le(zero, value) && le(value, pnl) && (m.paired || eq(value, pnl)))
  }
  function aggregated(m, n, rows, k, group) {
    check([m.warning, m.critical, m.paired].every(count) && m.warning + m.critical <= n && m.paired <= n)
    check(nonnegative(m.notional) && money(m.net) && money(m.pnl) && nonnegative(m.maintenance))
    if (group) check(eq(atom(m.net), mul(num(group.side === 'long' ? 1 : -1), atom(m.notional))))
    if (rows) {
      const items = rows.map((r) => r[k])
      for (const f of ['notional', 'pnl', 'maintenance', ...(group ? [] : ['net'])])
        check(eq(atom(m[f]), total(items, f)))
      for (const f of ['critical', 'warning', 'paired'])
        check(
          m[f] ===
            items.reduce(
              (sum, item) =>
                sum + (group ? Number(f === 'paired' ? item.paired : item.level === f) : item[f]),
              0
            )
        )
    }
  }

  function valid(r, q, actor) {
    try {
      check(
        typeof actor === 'string' &&
          actor.length > 0 &&
          r.actor === actor &&
          r.owner === (q.uid || actor) &&
          r.scope === (q.uid ? 'platform' : 'mine') &&
          typeof r.restricted === 'boolean'
      )
      check((!q.uid && !q.scope) || (q.uid && q.scope === 'platform'))
      check(
        time(r.asOfMs) &&
          time(r.serverMs) &&
          time(r.validUntilMs) &&
          r.asOfMs <= r.serverMs &&
          r.serverMs < r.validUntilMs &&
          r.validUntilMs <= r.asOfMs + 60000
      )
      check(
        typeof r.snapshot === 'string' &&
          r.snapshot.length <= 700 &&
          /^[\w-]+\.[\da-f]{64}$/.test(r.snapshot) &&
          (!q.snapshot || r.snapshot === q.snapshot)
      )
      check(
        equalScenario(r.scenario, q.scenario) &&
          Array.isArray(r.groups) &&
          r.groups.length <= 8 &&
          Array.isArray(r.items)
      )
      const seen = new Set(),
        levels = [0, 1, 2, 3, 5, 10],
        s = r.scenario
      for (const g of r.groups) {
        base(g, true)
        const name = exposureName(g)
        check(!seen.has(name) && count(g.count) && g.count > 0)
        seen.add(name)
        check(
          Object.entries(g.leverages).reduce((sum, [k, n]) => {
            check(levels.map(String).includes(k) && count(n) && n > 0)
            return sum + n
          }, 0) === g.count
        )
        if (g.mark === null) check(g.unpriced === g.count && g.markAt === null && g.live === null)
        else {
          check(
            g.unpriced === 0 &&
              positive(g.mark) &&
              time(g.markAt) &&
              g.markAt <= r.asOfMs &&
              g.markAt + 90000 >= r.validUntilMs
          )
          aggregated(g.live, g.count, null, 'live', g)
        }
        const expected = expectedPrice(s, g.mark, g.symbol)
        if (expected === null) check(g.trial === null && g.assumed === null)
        else {
          check(positive(g.assumed) && eq(atom(g.assumed), expected))
          aggregated(g.trial, g.count, null, 'trial', g)
        }
      }
      const t = r.total
      for (const f of ['count', 'unpriced'])
        check(count(t[f]) && t[f] === r.groups.reduce((n, g) => n + g[f], 0))
      check(eq(atom(t.margin), total(r.groups, 'margin')))
      for (const k of ['live', 'trial']) {
        if (t.unpriced || !t.count || (!s && k === 'trial')) check(t[k] === null)
        else aggregated(t[k], t.count, r.groups, k, null)
      }
      const d = q.detail
      if (!d) return r.detail === null && r.matches === 0 && r.more === false && !r.items.length
      check(
        ['symbol', 'side', 'filter', 'page'].every((k) => d[k] === r.detail[k]) &&
          own(exposureFilters, d.filter) &&
          count(d.page) &&
          (d.page === 0 || q.snapshot)
      )
      const g = r.groups.find((x) => x.symbol === d.symbol && x.side === d.side)
      const n = r.matches,
        start = d.page * 20,
        a = g.trial || g.live
      check(
        count(n) &&
          n <= g.count &&
          (start === 0 || start < n) &&
          r.items.length === Math.min(n - start, 20) &&
          r.more === start + 20 < n
      )
      if (d.filter === 'locked') check((g.locked === '0') === (n === 0))
      else
        check(
          n ===
            {
              all: g.count,
              watch: a ? a.warning + a.critical : 0,
              critical: a?.critical || 0,
              paired: a?.paired || 0
            }[d.filter]
        )
      const ids = new Set(),
        usage = {}
      for (const l of r.items) {
        base(l, true)
        check(
          l.symbol === g.symbol &&
            l.side === g.side &&
            time(l.created) &&
            typeof l.id === 'string' &&
            l.id.length > 0 &&
            l.id.length <= 64 &&
            !ids.has(l.id) &&
            !('buyer' in l || 'seller' in l)
        )
        ids.add(l.id)
        check(l.leverage === null || (levels.includes(l.leverage) && l.leverage > 0))
        const tier = l.leverage || 0
        usage[tier] = (usage[tier] || 0) + 1
        check(usage[tier] <= g.leverages[tier])
        for (const f of ['boundary', 'warningPrice']) check(l[f] === null || positive(l[f]))
        metric(l, 'live', g.mark)
        metric(l, 'trial', g.assumed)
        const m = l.trial || l.live
        check(
          {
            all: true,
            watch: m && m.level !== 'normal',
            critical: m?.level === 'critical',
            paired: m?.paired,
            locked: l.locked !== '0'
          }[d.filter]
        )
      }
      if (r.items.length === g.count) {
        for (const f of ['quantity', 'margin', 'locked']) check(eq(total(r.items, f), atom(g[f])))
        const weighted = r.items.reduce((sum, l) => add(sum, mul(atom(l.quantity), atom(l.entry))), zero)
        check(eq(div(weighted, atom(g.quantity)), atom(g.entry)))
        for (const k of ['live', 'trial']) if (g[k]) aggregated(g[k], g.count, r.items, k, g)
      }
      return true
    } catch {
      return false
    }
  }
  return { valid }
}
