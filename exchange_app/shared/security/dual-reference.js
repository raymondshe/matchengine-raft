// The desk uses native BigInt. The uni-app runtime supplies decimal.js
// because some webviews do not implement BigInt. No price passes via Number.
export const dualSource = 'bitget-mexc-usdt-v1'
export const dualRules = Object.freeze({
  maxSpreadPpm: 5000,
  maxBasisPpm: 20000,
  maxSkewMs: 5000,
  maxLagMs: 15000,
  validMs: 90000
})
export function dualStatus(s) {
  const codes = {
    ok: '采样正常',
    unchanged: '等待两家更新',
    waiting: '等待首笔采样',
    queued: '风控处理中',
    stale: '采样时间异常',
    missing: '缺少报价',
    invalid: '数据异常',
    conflict: '同一时点报价冲突',
    out_of_order: '报价时间倒退',
    duplicate: '重复报价',
    restricted: '来源受限',
    unavailable: '来源暂不可用',
    rate_limited: '行情限流',
    clock_gap: '时间差超限',
    spread: '来源价差超限',
    basis: '标记价偏离指数'
  }
  return Object.prototype.hasOwnProperty.call(codes, s) ? codes[s] : '等待核对'
}
const stamp = (n) => Number.isSafeInteger(n) && n >= 1000000000000 && n < 10000000000000
export const ppmText = (ppm) => (ppm / 10000).toFixed(4).replace(/\.?0+$/, '') + '%'
export function proofReader(decimal) {
  const D = decimal?.clone({ precision: 60 })
  const integer = (x) => (D ? new D(x) : BigInt(x))
  const add = (a, b) => (D ? a.plus(b) : a + b)
  const minus = (a, b) => (D ? a.minus(b) : a - b)
  const mul = (a, b) => (D ? a.times(b) : a * b)
  const div = (a, b) => (D ? a.dividedToIntegerBy(b) : a / b)
  const lt = (a, b) => (D ? a.lt(b) : a < b)
  const eq = (a, b) => (D ? a.eq(b) : a === b)
  function atoms(raw, final = false) {
    if (typeof raw !== 'string' || raw.length > 64 || !/^\d+(?:\.\d+)?$/.test(raw))
      throw Error('报价格式错误')
    const [whole, frac = ''] = raw.split('.')
    if (final && (frac.length > 8 || frac.endsWith('0') || /^0\d/.test(whole)))
      throw Error('入账报价格式错误')
    const x = add(integer(whole + frac.padEnd(8, '0').slice(0, 8)), integer(frac[8] >= '5' ? 1 : 0))
    if (lt(x, integer(1)) || lt(integer('100000000000000000'), x)) throw Error('报价超出范围')
    return x
  }
  const mean = (x, y) => div(add(add(x, y), integer(1)), integer(2))
  function spread(x, y) {
    const [low, high] = lt(x, y) ? [x, y] : [y, x]
    return div(add(mul(minus(high, low), integer(1000000)), minus(low, integer(1))), low)
  }
  function quote(v, symbol, bound, now) {
    const a = v.bitget,
      b = v.mexc,
      t = v.atMs
    if (
      v.symbol !== symbol ||
      !stamp(t) ||
      !stamp(v.receivedMs) ||
      v.receivedMs < bound ||
      v.receivedMs > now ||
      ![a.atMs, b.atMs].every(stamp) ||
      t !== Math.max(a.atMs, b.atMs) ||
      Math.abs(a.atMs - b.atMs) > 5000 ||
      v.receivedMs < t ||
      v.receivedMs - Math.min(a.atMs, b.atMs) > 15000
    )
      return false
    const x = atoms(a.mark),
      y = atoms(b.mark),
      i = atoms(a.index),
      j = atoms(b.index)
    const matches = (u, w, p) =>
      Number.isSafeInteger(p) && p >= 0 && p <= 5000 && eq(spread(u, w), integer(p))
    return (
      matches(x, y, v.markPpm) &&
      matches(i, j, v.indexPpm) &&
      !lt(integer(20000), spread(x, i)) &&
      !lt(integer(20000), spread(y, j)) &&
      eq(mean(x, y), atoms(v.mark, true)) &&
      eq(mean(i, j), atoms(v.index, true))
    )
  }
  function validatePage(p, { symbol, before, limit = 15, at, mark, index }) {
    try {
      if (
        p.source !== dualSource ||
        p.feed?.source !== dualSource ||
        p.symbol !== symbol ||
        !['BTC', 'ETH', 'BNB', 'SOL'].includes(symbol) ||
        !stamp(p.boundMs) ||
        !stamp(p.serverMs) ||
        p.serverMs < p.boundMs ||
        !Object.keys(dualRules).every((k) => p.rules[k] === dualRules[k]) ||
        !Array.isArray(p.items) ||
        p.items.length > limit ||
        (at && p.items.length !== 1)
      )
        return false
      let prev
      for (const v of p.items) {
        if (
          !quote(v, symbol, p.boundMs, p.serverMs) ||
          (before && v.atMs >= before) ||
          (at && (at !== v.atMs || (mark && mark !== v.mark) || (index && index !== v.index))) ||
          (prev && (v.bitget.atMs >= prev.bitget.atMs || v.mexc.atMs >= prev.mexc.atMs))
        )
          return false
        prev = v
      }
      return p.next === null || (!at && p.items.length === limit && p.next === prev.atMs)
    } catch {
      return false
    }
  }
  // A preflight precedes binding. It is never an operational price.
  validatePage.probe = (v,symbol,checked) => {
    try { return stamp(checked) && quote(v,symbol,0,checked) }
    catch { return false }
  }
  return validatePage
}
