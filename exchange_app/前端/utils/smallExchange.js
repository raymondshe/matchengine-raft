import Decimal from 'decimal.js'

const D = Decimal.clone({ precision: 64, rounding: Decimal.ROUND_FLOOR })
export const targets = ['BNB', 'USDT', 'BTC', 'ETH']
export const ceilings = [5, 10, 20]
const coins = [...targets, 'SOL']
const isId = (s) => typeof s === 'string' && /^[0-9a-f]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(s)
const amount = (s) => typeof s === 'string' && /^(?:0|[1-9]\d{0,11})(?:\.\d{1,8})?$/.test(s)
const positive = (s) => amount(s) && new D(s).gt(0)
const time = (n) => Number.isSafeInteger(n) && n > 0
const distinct = (list, key) => new Set(list.map((x) => x[key])).size === list.length
const proof = (s) =>
  typeof s === 'string' && s.length <= 4500 && /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]{43}$/.test(s)
export function sumSmall(rows, key) {
  return rows.reduce((n, x) => n.plus(x[key]), new D(0)).toFixed()
}
function matches(v, owner, params) {
  return (
    owner &&
    v?.owner === owner &&
    v.feeBps === 200 &&
    targets.includes(v.target) &&
    ['funding', 'spot'].includes(v.wallet) &&
    ceilings.includes(v.ceiling) &&
    (!params || ['wallet', 'target', 'ceiling'].every((k) => params[k] === v[k])) &&
    Array.isArray(v.items) &&
    v.items.length <= 4 &&
    v.items.every((x) => coins.includes(x?.asset) && x.asset !== v.target) &&
    distinct(v.items, 'asset')
  )
}
export function validOptions(v, owner, params) {
  return (
    !!matches(v, owner, params) &&
    time(v.serverMs) &&
    (v.nextMs === 0 || time(v.nextMs)) &&
    v.items.every(
      (x) =>
        amount(x.free) &&
        amount(x.held) &&
        (x.reason
          ? typeof x.reason === 'string'
          : positive(x.free) && amount(x.value) && positive(x.estimate) && new D(x.value).lt(v.ceiling))
    )
  )
}
function valid(v, owner, draft, params) {
  if (
    !matches(v, owner, params) ||
    v.kind !== 'convert_small' ||
    !isId(v.id) ||
    !v.items.length ||
    !time(v.issuedMs) ||
    !time(v.expiresMs) ||
    v.expiresMs - v.issuedMs !== 10000
  )
    return false
  if (draft) {
    if (!proof(v.proof) || v.atMs !== null || v.nextMs !== null || params?.items?.length !== v.items.length)
      return false
  } else if (
    !time(v.atMs) ||
    v.atMs < v.issuedMs ||
    v.atMs >= v.expiresMs ||
    v.nextMs !== v.atMs + 3600000 ||
    !distinct(v.items, 'fill')
  )
    return false
  for (const [i, row] of v.items.entries()) {
    const pick = params?.items?.[i]
    if (
      ![row.pay, row.fromPrice, row.toPrice, row.gross, row.receive].every(positive) ||
      !amount(row.fee) ||
      row.toPrice !== v.items[0].toPrice ||
      row.toMarkMs !== v.items[0].toMarkMs ||
      (row.asset === 'USDT' && (row.fromPrice !== '1' || row.fromMarkMs !== v.issuedMs)) ||
      (v.target === 'USDT' && (row.toPrice !== '1' || row.toMarkMs !== v.issuedMs)) ||
      ![row.fromMarkMs, row.toMarkMs].every(
        (t) => time(t) && t <= v.issuedMs && (v.atMs ?? v.issuedMs) - t <= 90000
      )
    )
      return false
    if (
      draft
        ? !pick ||
          pick.asset !== row.asset ||
          pick.free !== row.pay ||
          !amount(pick.held) ||
          row.fill !== null
        : !isId(row.fill)
    )
      return false
    if (
      new D(row.pay)
        .plus(pick?.held || 0)
        .times(row.fromPrice)
        .gte(v.ceiling)
    )
      return false
    const raw = new D(row.pay).mul(row.fromPrice).div(row.toPrice)
    if (
      !raw.toDP(8).eq(row.gross) ||
      !raw.mul('0.98').toDP(8).eq(row.receive) ||
      !new D(row.receive).plus(row.fee).eq(row.gross)
    )
      return false
  }
  return ['gross', 'fee', 'receive'].every((k) => sumSmall(v.items, k) === v[k])
}
export const validSmallQuote = (v, owner, params) => valid(v, owner, true, params)
export function validBatch(v, owner, quote) {
  if (!valid(v, owner, false)) return false
  if (!quote) return true
  const same = (x, y, keys) => keys.every((k) => x[k] === y?.[k])
  return (
    same(v, quote, [
      'id',
      'wallet',
      'target',
      'ceiling',
      'issuedMs',
      'expiresMs',
      'receive',
      'gross',
      'fee',
      'feeBps',
      'owner'
    ]) &&
    quote.items?.length === v.items.length &&
    v.items.every((x, i) =>
      same(x, quote.items[i], [
        'asset',
        'pay',
        'fromPrice',
        'toPrice',
        'fromMarkMs',
        'toMarkMs',
        'gross',
        'fee',
        'receive'
      ])
    )
  )
}
export function validSmallHistory(p, owner, reference = '', target = '') {
  return (
    p?.owner === owner &&
    p.scope === 'mine' &&
    Array.isArray(p.items) &&
    p.items.length <= 20 &&
    (p.next === null || (/^[1-9]\d{0,18}$/.test(p.next) && typeof p.next === 'string')) &&
    p.items.every(
      (x) =>
        validBatch(x, owner) &&
        (!target || x.target === target) &&
        (!reference || x.id === reference || x.items.some((t) => t.fill === reference))
    ) &&
    distinct(p.items, 'id')
  )
}
export function smallCommand(q) {
  return { kind: 'convert_small', quote: q.id, proof: q.proof }
}
export function validPending(p, owner) {
  const b = p?.body
  return (
    p?.owner === owner &&
    typeof p.key === 'string' &&
    p.key.length > 0 &&
    typeof p.nonce === 'string' &&
    /^[-\w]{12,96}$/.test(p.nonce) &&
    b?.kind === 'convert_small' &&
    b.quote === p.quote?.id &&
    proof(b.proof) &&
    b.proof === p.quote.proof &&
    validSmallQuote(p.quote, owner, p.selection)
  )
}
export function smallSource(p, owner, id, asset) {
  const r = p?.items?.[0]
  return validSmallHistory(p, owner, id) && r?.target === asset && r.id === id
    ? { id, asset, amount: r.receive }
    : null
}
