// All computations use integer atoms. uni-app provides Decimal on older WebViews.
export const batchId = (x) => typeof x === 'string' && /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(x)
const key = (x) => typeof x === 'string' && x.length > 0 && x.length <= 64
const sequence = (x) => typeof x === 'string' && /^[1-9]\d{0,18}$/.test(x)
const stamp = (x) => Number.isSafeInteger(x) && x >= 1000000000000 && x < 10000000000000
export const leverageLevels = [1, 2, 3, 5, 10]
export const leverageSides = { all: '多空全部', long: '多仓', short: '空仓' }
export const leverageMarkets = ['BTC', 'ETH', 'BNB', 'SOL']
const matching = (a, b) =>
  ['side', 'symbol', 'target', 'release'].every((k) => a[k] === b[k]) &&
  JSON.stringify(a.contracts) === JSON.stringify(b.contracts)
const signedFields = [
  'contract',
  'quantity',
  'entry',
  'side',
  'previous',
  'target',
  'direction',
  'release',
  'amount',
  'marginBefore',
  'marginAfter',
  'triggerBefore',
  'triggerAfter'
]
export function batchVerifier(decimal) {
  const D = decimal?.clone({ precision: 60 })
  const n = (x) => (D ? new D(x) : BigInt(x))
  const add = (a, b) => (D ? a.plus(b) : a + b)
  const sub = (a, b) => (D ? a.minus(b) : a - b)
  const mul = (a, b) => (D ? a.times(b) : a * b)
  const div = (a, b) => (D ? a.dividedToIntegerBy(b) : a / b)
  const lt = (a, b) => (D ? a.lt(b) : a < b)
  const eq = (a, b) => (D ? a.eq(b) : a === b)
  const max = (a, b) => (lt(a, b) ? b : a)
  const z = n(0),
    one = n(1),
    unit = n(100000000),
    cap = n('100000000000000000')
  function atoms(s, positive = false) {
    if (typeof s !== 'string' || !/^(?:0|[1-9]\d{0,12})(?:\.\d{0,7}[1-9])?$/.test(s))
      throw Error('金额格式有误')
    const [whole, digits = ''] = s.split('.')
    const value = n(whole + digits.padEnd(8, '0'))
    if (positive && eq(value, z)) throw Error('数量不能为零')
    return value
  }
  const maintenance = (q, p) => div(div(mul(q, p), unit), n(200))
  // A rounded long equity can fall on a maintenance step. Do not assume
  // monotonicity around that atom. Skip only intervals proven safe.
  function trigger(q, entry, long, cash) {
    let high = cap
    if (long) {
      for (let i = 0; i < 80; i++) {
        const m = maintenance(q, high)
        if (!lt(m, add(cash, div(mul(q, sub(high, entry)), unit)))) return high
        const allowance = sub(m, cash)
        const upper = add(add(mul(q, entry), mul(allowance, unit)), lt(allowance, z) ? z : sub(unit, one))
        if (lt(upper, q)) return null
        high = div(upper, q)
      }
      throw Error('强平触发价无法复算')
    }
    const hit = (p) => !lt(maintenance(q, p), sub(cash, div(mul(q, sub(p, entry)), unit)))
    if (!hit(high)) return null
    let low = one
    while (lt(low, high)) {
      const mid = div(add(low, high), n(2))
      if (hit(mid)) high = mid
      else low = add(mid, one)
    }
    return low
  }
  const threshold = (actual, want) => (want === null ? actual === null : eq(atoms(actual, true), want))
  function check(t, owner, at, posted, expected) {
    const spec = t.request
    if (
      !batchId(t.id) ||
      !key(owner) ||
      t.owner !== owner ||
      t.kind !== 'leverage_batch' ||
      !stamp(at) ||
      !stamp(t.quotedMs) ||
      t.expiresMs !== t.quotedMs + 60000 ||
      at < t.quotedMs ||
      at >= t.expiresMs ||
      !stamp(t.markAt) ||
      t.markAt > at ||
      at - t.markAt > 90000 ||
      !leverageMarkets.includes(spec.symbol) ||
      !['long', 'short', 'all'].includes(spec.side) ||
      !leverageLevels.includes(spec.target) ||
      typeof spec.release !== 'boolean' ||
      !Array.isArray(spec.contracts) ||
      !spec.contracts.every(key) ||
      new Set(spec.contracts).size !== spec.contracts.length ||
      !Array.isArray(t.skipped) ||
      !Array.isArray(t.lines) ||
      !t.lines.length ||
      t.lines.length + t.skipped.length > 32 ||
      (posted && !sequence(t.seq))
    )
      return false
    if (expected) {
      if (!matching(spec, posted ? expected.request : expected)) return false
      if (
        posted &&
        (['id', 'owner', 'quotedMs', 'expiresMs', 'mark', 'add', 'remove', 'freeBefore', 'freeAfter'].some(
          (k) => t[k] !== expected[k]
        ) ||
          t.lines.length !== expected.lines.length ||
          JSON.stringify(t.skipped) !== JSON.stringify(expected.skipped))
      )
        return false
    }
    const seen = new Set(),
      refs = new Set(),
      mark = atoms(t.mark, true)
    let totalAdd = z,
      totalRemove = z,
      free = atoms(t.freeBefore)
    if (lt(cap, mark)) return false
    const valid = (r) => {
      if (
        !key(r.contract) ||
        seen.has(r.contract) ||
        !['long', 'short'].includes(r.side) ||
        (spec.side !== 'all' && r.side !== spec.side) ||
        !leverageLevels.includes(r.previous)
      )
        return false
      seen.add(r.contract)
      return true
    }
    for (const r of t.skipped) {
      if (!valid(r) || r.previous !== spec.target) return false
      atoms(r.quantity, true)
      atoms(r.entry, true)
      atoms(r.margin)
    }
    for (const [i, r] of t.lines.entries()) {
      if (!valid(r) || r.target !== spec.target || r.previous === r.target) return false
      const q = atoms(r.quantity, true),
        entry = atoms(r.entry, true),
        cash = atoms(r.marginBefore),
        after = atoms(r.marginAfter, true),
        long = r.side === 'long'
      const value = mul(q, mark),
        den = mul(unit, n(r.target))
      const initial = div(add(value, sub(den, one)), den)
      const pnl = div(mul(q, long ? sub(mark, entry) : sub(entry, mark)), unit)
      const m = maintenance(q, mark)
      const floor = max(one, max(sub(initial, pnl), m))
      const release = spec.release && r.target > r.previous && lt(floor, cash)
      if (
        r.release !== release ||
        !lt(m, add(cash, pnl)) ||
        !lt(m, add(after, pnl)) ||
        !eq(after, release ? floor : max(cash, floor)) ||
        !threshold(r.triggerBefore, trigger(q, entry, long, cash)) ||
        !threshold(r.triggerAfter, trigger(q, entry, long, after))
      )
        return false
      const amount = atoms(r.amount)
      if (
        !eq(amount, release ? sub(cash, after) : sub(after, cash)) ||
        r.direction !== (release ? 'remove' : eq(amount, z) ? 'keep' : 'add')
      )
        return false
      if (release) {
        if (!eq(totalAdd, z)) return false
        totalRemove = add(totalRemove, amount)
      } else totalAdd = add(totalAdd, amount)
      if (
        posted &&
        (!batchId(r.id) ||
          refs.has(r.id) ||
          !sequence(r.seq) ||
          r.owner !== owner ||
          r.symbol !== spec.symbol ||
          r.mark !== t.mark ||
          r.markAt !== t.markAt ||
          !stamp(r.createdMs) ||
          r.createdMs < t.quotedMs ||
          r.createdMs > at ||
          r.state !== 'adjusted' ||
          r.asset !== 'USDT' ||
          (eq(amount, z) ? r.movement !== null : !sequence(r.movement)) ||
          !eq(free, atoms(r.freeBefore)) ||
          (expected && signedFields.some((k) => r[k] !== expected.lines[i][k])))
      )
        return false
      free = add(free, sub(cash, after))
      if (posted) {
        refs.add(r.id)
        if (!eq(free, atoms(r.freeAfter))) return false
      }
    }
    if (
      spec.contracts.length &&
      (seen.size !== spec.contracts.length || !spec.contracts.every((k) => seen.has(k)))
    )
      return false
    return (
      eq(totalAdd, atoms(t.add)) &&
      eq(totalRemove, atoms(t.remove)) &&
      (lt(free, z)
        ? !posted && t.freeAfter === null && eq(atoms(t.missing), sub(z, free))
        : eq(free, atoms(t.freeAfter)) && t.missing === '0')
    )
  }
  return {
    preview(q, owner, spec) {
      try {
        return (
          check(q.terms, owner, q.serverMs, false, spec) &&
          (q.terms.freeAfter === null
            ? q.stamp === null
            : typeof q.stamp === 'string' && /^[a-f0-9]{64}$/.test(q.stamp))
        )
      } catch {
        return false
      }
    },
    receipt(r, owner, expected) {
      try {
        return check(r, owner, r.createdMs, true, expected)
      } catch {
        return false
      }
    },
    lots(page, owner, symbol, side) {
      try {
        return (
          page.owner === owner &&
          page.symbol === symbol &&
          page.side === side &&
          page.items.length <= 12 &&
          page.items.every(
            (x) =>
              key(x.contract) &&
              ['short', 'long'].includes(x.side) &&
              (side === 'all' || x.side === side) &&
              (x.previous === null || leverageLevels.includes(x.previous)) &&
              atoms(x.quantity, true) != null &&
              atoms(x.entry, true) != null &&
              atoms(x.margin) != null
          ) &&
          (page.next === null || sequence(page.next))
        )
      } catch {
        return false
      }
    }
  }
}
export function leverageCommand(q) {
  const { request, id, quotedMs } = q.terms
  return { kind: 'leverage_batch', id, symbol: request.symbol, request, quotedMs, stamp: q.stamp }
}
