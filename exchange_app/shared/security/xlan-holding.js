// Keep these versioned amounts aligned with the Rust schedule. The desk uses
// BigInt while uni-app supplies Decimal for webviews without native BigInt.
export const holdingLevels = Object.freeze(['0.05', '0.5', '5', '50', '250'])
const names = ['off', 'follow', ...holdingLevels.map((_, i) => 'vip' + (i + 1))]
export const validHoldingRule = (r) => r === undefined || names.includes(r)
export const validHoldingLevels = (v) =>
  Array.isArray(v) && v.length === holdingLevels.length && holdingLevels.every((s, i) => s === v[i])
export function holdingName(r = 'off') {
  if (r === 'off') return '关闭'
  if (r === 'follow') return '自动跟随'
  const level = holdingLevels[names.indexOf(r) - 2]
  return level ? '固定 ' + level + ' XLAN' : '未知规则'
}
export function holdingModel(Decimal) {
  const parse = (s, fee = false) => {
    if (
      typeof s !== 'string' ||
      !/^(0|[1-9]\d{0,10})(\.\d{0,7}[1-9])?$/.test(s) ||
      (!fee && s.split('.')[0].length > 9)
    )
      throw Error('金额格式错误')
    const [whole, part = ''] = s.split('.')
    const digits = whole + part.padEnd(8, '0')
    return Decimal ? new Decimal(digits) : BigInt(digits)
  }
  const plus = (a, b) => (Decimal ? a.plus(b) : a + b)
  const minus = (a, b) => (Decimal ? a.minus(b) : a - b)
  const lt = (a, b) => (Decimal ? a.lt(b) : a < b)
  const eq = (a, b) => (Decimal ? a.eq(b) : a === b)
  const min = (a, b) => (lt(a, b) ? a : b)
  const max = (a, b) => (lt(a, b) ? b : a)
  const zero = parse('0'),
    cap = parse('100000000')
  function format(n) {
    const s = n.toString().padStart(9, '0')
    return (s.slice(0, -8) + '.' + s.slice(-8)).replace(/\.?0+$/, '')
  }
  function plan(rule, free, locked, reserve) {
    if (!names.slice(1).includes(rule)) return null
    const f = parse(free),
      h = parse(locked),
      r = parse(reserve),
      total = plus(f, h)
    if (lt(cap, total) || lt(cap, r)) throw Error('余额超限')
    const floor =
      rule === 'follow'
        ? holdingLevels.reduce((a, v) => (lt(total, parse(v)) ? a : v), '0')
        : holdingLevels[names.indexOf(rule) - 2]
    const keepFree = format(min(f, max(r, minus(parse(floor), h))))
    return { rule, free, locked, reserve, floor, keepFree }
  }
  function valid(proof, rule, free, locked, reserve, remaining, amount, cause) {
    try {
      if (!proof || !rule || rule === 'off') return false
      const p = plan(rule, free, locked, reserve)
      if (!p || !Object.keys(p).every((k) => proof[k] === p[k])) return false
      const balance = minus(parse(free), parse(p.keepFree))
      const left = remaining === null ? cap : parse(remaining)
      if (lt(cap, left) || !eq(min(balance, left), parse(amount))) return false
      const reason = lt(left, balance)
        ? 'daily'
        : free !== '0' && lt(plus(parse(reserve), parse(locked)), parse(p.floor))
          ? 'holding'
          : lt(zero, parse(reserve)) && free !== '0'
            ? 'reserve'
            : 'balance'
      return cause === null || cause === reason
    } catch {
      return false
    }
  }
  // Check that a displayed limitation actually reduced the maximum refund.
  // Compare integer units to match both rounds of the Rust settlement.
  const mul = (a, b) => (Decimal ? a.mul(b) : a * b)
  const div = (a, b) => (Decimal ? a.divToInt(b) : a / b)
  const scale = parse('1'),
    five = Decimal ? new Decimal(5) : BigInt(5)
  function discount(x, amount, mode, price) {
    try {
      const rate = parse(price, true),
        paid = parse(x.paid, true),
        refund = parse(x.refund, true)
      if (!['earn', 'auto'].includes(mode) || !lt(zero, paid)) return false
      if (mode === 'earn' || eq(rate, zero))
        return eq(refund, zero) && x.limitedBy === null && x.state !== 'spent'
      const ceiling = min(div(paid, five), div(mul(cap, scale), rate))
      const actual = min(ceiling, div(mul(parse(amount), scale), rate))
      if (!eq(refund, actual) || (x.limitedBy !== null) !== lt(actual, ceiling)) return false
      if (eq(actual, zero)) return x.state !== 'spent'
      const cost = div(plus(mul(actual, rate), minus(scale, parse('0.00000001'))), scale)
      return x.state === 'spent' && x.delta === '-' + format(cost)
    } catch {
      return false
    }
  }
  function receipt(x) {
    const b = x?.budget
    if (!b || !('holding' in b)) return x?.limitedBy !== 'holding'
    try {
      const h = b.holding
      const used = parse(b.usedBefore),
        after = parse(b.usedAfter)
      const left = b.dailyLimit === null ? null : format(max(zero, minus(parse(b.dailyLimit), used)))
      if (!valid(h, h.rule, b.freeBefore, h.locked, b.reserve, left, b.spendable, x.limitedBy)) return false
      if (!discount(x, b.spendable, x.mode, x.rate)) return false
      const change = parse(x.delta.replace(/^-/, ''))
      const burn = x.delta.startsWith('-') ? change : zero
      const total = plus(parse(b.freeBefore), parse(h.locked))
      return (
        !lt(parse(b.spendable), burn) &&
        eq(plus(used, burn), after) &&
        eq(parse(x.balanceAfter), x.delta.startsWith('-') ? minus(total, change) : plus(total, change))
      )
    } catch {
      return false
    }
  }
  return { plan, valid, receipt, discount }
}
