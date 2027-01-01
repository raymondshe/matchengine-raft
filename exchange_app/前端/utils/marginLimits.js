import Decimal from 'decimal.js'
import { factors, nextLimitVersion, validLimitRecord } from '../../shared/security/margin-limits.js'

const N = Decimal.clone({ precision: 64 })
const max = new N('92233720368.54775807')
const coin = (s) => typeof s === 'string' && /^(0|[1-9]\d{0,10})(\.\d{1,8})?$/.test(s) && new N(s).lte(max)
const truncate = (n, d = 8) => n.toDP(d, N.ROUND_DOWN).toFixed()
function value(a) {
  const b = a.assets[a.symbol],
    q = a.assets.USDT
  const price = a.fresh ? new N(a.markPrice) : new N(0)
  const total = (h) => new N(h.free).plus(h.held)
  const assets = total(q).plus(total(b).times(price))
  const debt = new N(q.owed).plus(price.times(b.owed))
  const equity = assets.minus(debt)
  return { price, assets, debt, equity }
}
export function validLimits(a, symbol) {
  const r = a?.leverageLimit
  if (
    !r ||
    a.symbol !== symbol ||
    !['BTC', 'ETH', 'BNB', 'SOL'].includes(symbol) ||
    a.wallet !== 'margin:' + symbol ||
    !nextLimitVersion(r.revision) ||
    !factors.includes(r.factor) ||
    (r.revision === '0' && r.factor !== '3') ||
    typeof r.cooling !== 'boolean' ||
    typeof a.fresh !== 'boolean' ||
    !Array.isArray(r.options) ||
    r.options.length !== 5 ||
    (a.fresh && (!coin(a.markPrice) || !new N(a.markPrice).gt(0)))
  )
    return false
  const base = a.assets?.[symbol],
    quote = a.assets?.USDT
  if (
    ![base, quote].every(
      (h) =>
        h &&
        [h.free, h.held, h.owed, h.principal, h.interest, h.pool, h.maxBorrow].every(coin) &&
        new N(h.principal).plus(h.interest).eq(h.owed)
    )
  )
    return false
  const { assets, equity, price } = value(a)
  const current = a.fresh && equity.gt(0) ? assets.div(equity).toFixed(4, N.ROUND_DOWN) : null
  if (current !== r.current || r.hasDebt !== [base, quote].some((h) => new N(h.owed).gt(0))) return false
  return factors.every((k, i) => {
    const row = r.options[i]
    const headroom = equity.mul(k).minus(assets)
    const within = a.fresh ? headroom.gte(0) : r.hasDebt ? null : true
    const cap = (h, unit) =>
      !a.fresh || r.cooling
        ? '0'
        : truncate(
            N.max(0, N.min('1000000000', headroom.div(unit), h.pool, max.minus(h.free), max.minus(h.owed)))
          )
    return (
      row?.factor === k &&
      row.within === within &&
      row.quote === cap(quote, 1) &&
      row.base === cap(base, price) &&
      (k !== r.factor || (base.maxBorrow === row.base && quote.maxBorrow === row.quote))
    )
  })
}
export function limitDraft(a, factor) {
  if (!validLimits(a, a?.symbol) || !factors.includes(factor)) return null
  const r = a.leverageLimit
  const row = r.options[factors.indexOf(factor)]
  return {
    ...row,
    prior: r.factor,
    expected: r.revision,
    symbol: a.symbol,
    changed: r.factor !== factor,
    blocked: r.cooling && +factor > +r.factor,
    command: { kind: 'margin_limit', factor, symbol: a.symbol, expected: r.revision }
  }
}
// A transfer raises assets and equity by the same value. Repayment from
// existing isolated funds reduces assets and debt without changing equity.
export function limitGap(a, factor) {
  if (!a?.fresh || !validLimits(a, a.symbol) || !factors.includes(factor)) return null
  const { assets, debt, equity, price } = value(a)
  const gap = assets.minus(equity.times(factor))
  if (gap.lte(0) || debt.isZero()) return null
  if (factor === '1') return { clear: true, deposit: null, repay: null }
  const up = (n) => n.toDP(8, N.ROUND_UP)
  const deposit = up(gap.div(new N(factor).minus(1)))
  let repay = null
  for (const coin of ['USDT', a.symbol]) {
    const amount = up(N.min(debt, gap).div(coin === 'USDT' ? 1 : price)),
      source = a.assets[coin]
    if (amount.lte(source.free) && amount.lte(source.owed)) {
      repay = { amount: amount.toFixed(), coin }
      break
    }
  }
  return {
    clear: false,
    deposit:
      deposit.lte('1000000000') && deposit.plus(a.assets.USDT.free).lte(max) ? deposit.toFixed() : null,
    repay
  }
}

export function confirmedLimit(result, owner, draft) {
  const r = result?.marginLimit
  return (
    !!owner &&
    result?.owner === owner &&
    !!draft &&
    validLimitRecord(r, draft.symbol) &&
    r.previous === draft.prior &&
    r.revision === nextLimitVersion(draft.expected) &&
    r.factor === draft.factor
  )
}
export function loanEffect(a, coin, quantity) {
  if (
    !a?.fresh ||
    !validLimits(a, a.symbol) ||
    !['USDT', a.symbol].includes(coin) ||
    typeof quantity !== 'string' ||
    !/^(?:\d{1,10}(?:\.\d{1,8})?|\.\d{1,8})$/.test(quantity)
  )
    return null
  const amount = new N(quantity)
  if (!amount.gt(0) || amount.gt(a.assets[coin].maxBorrow)) return null
  const { assets, debt, equity, price } = value(a)
  if (!equity.gt(0)) return null
  const increase = amount.mul(coin === 'USDT' ? 1 : price)
  const after = debt.plus(increase)
  return {
    multiple: assets.plus(increase).div(equity).toFixed(4, N.ROUND_DOWN),
    debt: truncate(after),
    interest: truncate(amount.times(6).div(36500)),
    factor: a.leverageLimit.factor,
    coin
  }
}
