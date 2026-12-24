export const transferCoins = ['USDT', 'ETH', 'BTC', 'BNB', 'SOL']
export const transferWallets = [
  'funding',
  'spot',
  'futures',
  ...transferCoins.slice(1).map((x) => 'margin:' + x)
]
export const transferId = (x) =>
  typeof x === 'string' && /^[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(x)
const seq = (x) => typeof x === 'string' && /^[1-9]\d{0,18}$/.test(x)
const money = (x) => typeof x === 'string' && /^(0|[1-9]\d{0,10})(?:\.\d{0,7}[1-9])?$/.test(x)
const atoms = (x) => {
  const [u, f = ''] = x.split('.')
  return u + f.padEnd(8, '0')
}
const supports = (w, a) =>
  transferWallets.includes(w) &&
  (a === 'USDT' || w === 'spot' || w === 'funding' || w === 'margin:' + a || (w === 'futures' && a === 'BNB'))
const key = (w, a) => w + '/' + a
const sameItem = (x, y) =>
  x.from === y?.from && x.to === y?.to && x.asset === y?.asset && x.amount === y?.amount
const sameList = (a, b) => Array.isArray(b) && a.length === b.length && a.every((r, i) => sameItem(r, b[i]))
// Desktop uses native integers. The app passes decimal.js for older webviews.
function exact(free, after, deltas) {
  return deltas.reduce((n, d) => n + BigInt(d), BigInt(free)) === BigInt(after)
}
export function transferChecker(equal = exact) {
  function terms(t, owner, items) {
    if (
      !transferId(t?.id) ||
      !transferId(owner) ||
      t.owner !== owner ||
      !Number.isSafeInteger(t.quotedMs) ||
      t.quotedMs <= 0 ||
      t.expiresMs !== t.quotedMs + 60000 ||
      !Array.isArray(t.items) ||
      !t.items.length ||
      t.items.length > 12 ||
      !Array.isArray(t.balances)
    )
      return false
    const routes = new Set(),
      parts = new Map()
    for (const s of t.items) {
      if (
        !s ||
        !transferCoins.includes(s.asset) ||
        !supports(s.from, s.asset) ||
        !supports(s.to, s.asset) ||
        s.from === s.to ||
        !money(s.amount) ||
        s.amount === '0'
      )
        return false
      const n = atoms(s.amount)
      if (n.length > 18 || (n.length === 18 && n > '100000000000000000')) return false
      const route = key(s.from, s.asset) + '/' + s.to
      if (routes.has(route)) return false
      routes.add(route)
      for (const w of [s.from, s.to]) {
        const k = key(w, s.asset),
          out = w === s.from,
          values = parts.get(k) || []
        if (values.length && values[0].startsWith('-') !== out) return false
        values.push((out ? '-' : '') + n)
        parts.set(k, values)
      }
    }
    if (items && !sameList(t.items, items)) return false
    for (const r of t.balances) {
      if (!r || !money(r.free) || !money(r.held) || !money(r.after) || !(r.last === '0' || seq(r.last)))
        return false
      const k = key(r.wallet, r.asset),
        changes = parts.get(k)
      if (!changes || !equal(atoms(r.free), atoms(r.after), changes)) return false
      parts.delete(k)
    }
    return !parts.size
  }
  function preview(q, owner, items) {
    return (
      terms(q?.terms, owner, items) &&
      Number.isSafeInteger(q.serverMs) &&
      q.serverMs >= q.terms.quotedMs &&
      q.serverMs < q.terms.expiresMs &&
      typeof q.stamp === 'string' &&
      /^[0-9a-f]{64}$/.test(q.stamp)
    )
  }
  function receipt(r, owner, expected) {
    const t = r?.terms
    if (
      r?.kind !== 'transfer_batch' ||
      !terms(t, owner, expected?.items) ||
      r.id !== t.id ||
      r.owner !== owner ||
      !seq(r.seq) ||
      !Number.isSafeInteger(r.atMs) ||
      r.atMs < t.quotedMs ||
      r.atMs >= t.expiresMs ||
      !Array.isArray(r.postings) ||
      r.postings.length !== t.items.length
    )
      return false
    if (
      expected &&
      (expected.id !== t.id ||
        expected.quotedMs !== t.quotedMs ||
        expected.owner !== owner ||
        expected.balances.length !== t.balances.length ||
        !t.balances.every((p, i) =>
          ['wallet', 'asset', 'free', 'held', 'after', 'last'].every((k) => p[k] === expected.balances[i][k])
        ))
    )
      return false
    let prior = ''
    const seen = new Set()
    const greater = (x, y) => x.length > y.length || (x.length === y.length && x > y)
    return r.postings.every((p) => {
      if (
        !transferId(p?.reference) ||
        seen.has(p.reference) ||
        !seq(p.debit) ||
        !seq(p.credit) ||
        !greater(p.debit, prior) ||
        !greater(p.credit, p.debit)
      )
        return false
      seen.add(p.reference)
      prior = p.credit
      return true
    })
  }
  function page(p, owner, scope, filters = {}) {
    if (!owner || p?.owner !== owner || p.scope !== scope || !Array.isArray(p.items) || p.items.length > 50)
      return false
    let before = filters.before || ''
    for (const r of p.items) {
      if (
        !receipt(r, scope === 'mine' ? owner : r?.owner) ||
        (filters.uid && r.owner !== filters.uid) ||
        (filters.asset && !r.terms.items.some((s) => s.asset === filters.asset)) ||
        (filters.reference &&
          r.id !== filters.reference &&
          !r.postings.some((s) => s.reference === filters.reference)) ||
        (before && (before.length < r.seq.length || (before.length === r.seq.length && r.seq >= before)))
      )
        return false
      before = r.seq
    }
    return p.next === null || (p.items.length > 0 && p.next === before)
  }
  return { preview, receipt, page }
}
