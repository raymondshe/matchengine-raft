export const factors = Object.freeze(['1', '1.5', '2', '2.5', '3'])
const symbols = ['BTC', 'ETH', 'BNB', 'SOL']
const id = (s) => typeof s === 'string' && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(s)
const seq = (s) => typeof s === 'string' && /^(0|[1-9]\d{0,18})$/.test(s)
export function nextLimitVersion(v) {
  if (!seq(v)) return null
  let i = v.length - 1
  while (i >= 0 && v[i] === '9') i--
  return (i < 0 ? '1' : v.slice(0, i) + String(Number(v[i]) + 1)) + '0'.repeat(v.length - i - 1)
}
export function validLimitRecord(r, symbol) {
  return (
    !!r &&
    id(r.id) &&
    r.symbol === symbol &&
    symbols.includes(symbol) &&
    seq(r.revision) &&
    r.revision !== '0' &&
    factors.includes(r.factor) &&
    factors.includes(r.previous) &&
    r.factor !== r.previous &&
    (r.revision !== '1' || r.previous === '3') &&
    r.state === (+r.factor < +r.previous ? 'lowered' : 'raised') &&
    r.asset === symbol &&
    r.amount === r.factor &&
    r.wallet === 'margin:' + symbol &&
    Number.isSafeInteger(r.changedMs) &&
    r.changedMs > 0 &&
    r.created === Math.floor(r.changedMs / 1000)
  )
}
export function validLimitHistory(p, owner, symbol, before = null, limit = 12) {
  if (
    !p ||
    !owner ||
    p.owner !== owner ||
    p.symbol !== symbol ||
    !symbols.includes(symbol) ||
    !seq(p.revision) ||
    !factors.includes(p.factor) ||
    !Array.isArray(p.items) ||
    p.items.length > limit ||
    new Set(p.items.map((x) => x?.id)).size !== p.items.length
  )
    return false
  const rows = p.items
  if (!rows.length) return p.next === null && p.revision === '0' && p.factor === '3' && !before
  if (!before && (rows[0]?.revision !== p.revision || rows[0]?.factor !== p.factor)) return false
  if (
    p.next !== (rows[rows.length - 1]?.revision === '1' ? null : rows[rows.length - 1]?.revision) ||
    (p.next !== null && rows.length !== limit)
  )
    return false
  return rows.every((r, i) => {
    if (
      !validLimitRecord(r, symbol) ||
      ![r.draws, r.transfers].every((n) => Number.isSafeInteger(n) && n >= 0) ||
      (r.factor === '3' && (r.draws || r.transfers))
    )
      return false
    const prev = i ? rows[i - 1].revision : before
    return (!prev || nextLimitVersion(r.revision) === prev) && (!i || rows[i - 1].previous === r.factor)
  })
}
