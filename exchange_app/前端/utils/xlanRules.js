import Decimal from 'decimal.js'
import { holdingModel, validHoldingLevels, validHoldingRule } from '../../shared/security/xlan-holding.js'

const Units = Decimal.clone({ precision: 60 })
const holdings = holdingModel(Units)
const cap = '100000000'
export const scopes = { spot: '现货', margin: '逐仓', perp: '永续' }
export const limits = {
  holding: '持币保护',
  reserve: '保留可用余额',
  daily: '每日抵扣上限',
  balance: '可用余额不足'
}
const types = ['off', 'earn', 'auto']
const seq = (x) => typeof x === 'string' && /^[1-9]\d{0,18}$/.test(x)
const money = (n) =>
  typeof n === 'string' && /^(0|[1-9]\d{0,8})(\.\d{1,8})?$/.test(n) && new Units(n).lte(cap)
const positive = (n) => money(n) && new Units(n).gt(0)
const validRule = (r) =>
  r &&
  (r.revision === '0' || seq(r.revision)) &&
  Object.keys(scopes).every((k) => types.includes(r.scopes?.[k])) &&
  r.scopes.spot === r.mode &&
  validHoldingRule(r.holdingRule) &&
  money(r.reserve) &&
  (r.dailyLimit === null || positive(r.dailyLimit))
const remaining = (n, used) => (n === null ? null : Units.max(0, new Units(n).minus(used)).toFixed())
export const spendable = (free, reserve, daily, used) =>
  Units.max(0, Units.min(new Units(free).minus(reserve), remaining(daily, used) ?? cap)).toFixed()
export function sameRules(a, b) {
  return (
    !!a &&
    !!b &&
    Object.keys(scopes).every((k) => a.scopes?.[k] === b.scopes?.[k]) &&
    (a.holdingRule ?? 'off') === (b.holdingRule ?? 'off') &&
    a.reserve === b.reserve &&
    a.dailyLimit === b.dailyLimit
  )
}
export function uniform(r) {
  return (
    !r?.scopes ||
    ((r.holdingRule ?? 'off') === 'off' &&
      Object.values(r.scopes).every((m) => m === r.mode) &&
      r.reserve === '0' &&
      r.dailyLimit === null)
  )
}
export function ruleDraft(r) {
  return {
    holdingRule: r.holdingRule ?? 'off',
    scopes: { ...r.scopes },
    reserve: r.reserve,
    dailyLimit: r.dailyLimit ?? ''
  }
}
export function previewRules(current, draft) {
  if (!validRule(current) || !money(current.available) || !money(current.budget?.used))
    return { error: '请刷新星澜币账户' }
  const parse = (s, empty) =>
    s === ''
      ? empty
      : typeof s === 'string' && /^(?:\d{1,9}(?:\.\d{1,8})?|\.\d{1,8})$/.test(s)
        ? new Units(s).toFixed()
        : undefined
  const reserve = parse(draft?.reserve, '0')
  const dailyLimit = parse(draft?.dailyLimit, null)
  if (!money(reserve)) return { error: '保留余额需在 0 至 1 亿之间，最多 8 位小数' }
  if (dailyLimit !== null && !positive(dailyLimit))
    return { error: '上限须为正数，最多 1 亿及 8 位小数。留空表示不限额。' }
  const name = draft?.holdingRule
  if (
    !validHoldingRule(name) ||
    !name ||
    (name !== 'off' && (!validHoldingLevels(current.holdingLevels) || !money(current.locked)))
  )
    return { error: '请刷新并重新选择持币保护' }
  const rule = {
    ...(name !== 'off' ? { holdingRule: name } : {}),
    scopes: { ...draft.scopes },
    mode: draft.scopes.spot,
    reserve,
    dailyLimit,
    revision: current.revision
  }
  if (!validRule(rule)) return { error: '请选择三个市场的手续费方式' }
  let holding
  try {
    holding = holdings.plan(name, current.available, current.locked, reserve)
  } catch {
    return { error: '请刷新并核对持币总量' }
  }
  const amount = spendable(current.available, holding?.keepFree ?? reserve, dailyLimit, current.budget.used)
  return {
    rule,
    holding,
    amount,
    changed: !sameRules(current, rule),
    body: {
      kind: 'set_xlan_rules',
      expected: current.revision,
      ...(current.holdingLevels || current.holdingRule ? { holdingRule: name } : {}),
      spot: rule.mode,
      margin: rule.scopes.margin,
      perp: rule.scopes.perp,
      reserve,
      dailyLimit
    }
  }
}
export function validChanges(changes, before) {
  const rows = changes?.items
  if (
    !Array.isArray(rows) ||
    rows.length > 10 ||
    (changes.next !== null && (rows.length !== 10 || changes.next !== rows[9]?.revision))
  )
    return false
  return rows.every((r, i) => {
    const prev = i ? rows[i - 1].revision : before
    return (
      validRule(r) &&
      seq(r.revision) &&
      (!prev || new Units(r.revision).lt(prev)) &&
      Number.isSafeInteger(r.createdMs) &&
      r.createdMs > 0 &&
      (r.afterFill === '0' || seq(r.afterFill))
    )
  })
}
export function validControls(p) {
  if (
    !p ||
    !['holdingRule', 'holdingLevels', 'scopes', 'budget', 'changes', 'reserve', 'dailyLimit'].some(
      (k) => k in p
    )
  )
    return true
  const b = p.budget
  if (
    !validRule(p) ||
    ('holdingLevels' in p && !validHoldingLevels(p.holdingLevels)) ||
    !money(p.available) ||
    !money(p.spent) ||
    !money(b?.used) ||
    !money(b.spendable) ||
    new Units(b.used).gt(p.spent) ||
    !Number.isSafeInteger(b.serverMs) ||
    b.serverMs <= 0 ||
    b.resetMs !== (Math.floor((b.serverMs + 28800000) / 86400000) + 1) * 86400000 - 28800000 ||
    !validChanges(p.changes)
  )
    return false
  const latest = p.changes.items[0]
  if (p.revision === '0' ? !!latest : latest?.revision !== p.revision || !sameRules(p, latest)) return false
  return (
    b.remaining === remaining(p.dailyLimit, b.used) &&
    (p.holdingRule && p.holdingRule !== 'off'
      ? !!p.holdingLevels &&
        holdings.valid(
          b.holding,
          p.holdingRule,
          p.available,
          p.locked,
          p.reserve,
          b.remaining,
          b.spendable,
          null
        )
      : !('holding' in b) && b.spendable === spendable(p.available, p.reserve, p.dailyLimit, b.used))
  )
}
export function validBudgetProof(x) {
  if (!x) return false
  const b = x.budget
  if (!b) return !('rulesRevision' in x || 'limitedBy' in x || 'budget' in x)
  if (
    !holdings.receipt(x) ||
    typeof x.delta !== 'string' ||
    !seq(x.rulesRevision) ||
    ![null, ...Object.keys(limits)].includes(x.limitedBy) ||
    ![b.reserve, b.freeBefore, b.usedBefore, b.usedAfter, b.spendable].every(money) ||
    (b.dailyLimit !== null && !positive(b.dailyLimit)) ||
    !money(x.balanceAfter) ||
    !money(x.delta.replace(/^-/, '')) ||
    (x.limitedBy !== null && (x.mode !== 'auto' || !new Units(x.rate).gt(0)))
  )
    return false
  const burn = Units.max(0, new Units(x.delta).negated())
  return (
    new Units(b.freeBefore).plus(x.delta).lte(x.balanceAfter) &&
    burn.lte(b.spendable) &&
    new Units(b.usedBefore).plus(burn).eq(b.usedAfter) &&
    b.spendable === spendable(b.freeBefore, b.holding?.keepFree ?? b.reserve, b.dailyLimit, b.usedBefore)
  )
}
export function xlanMarketMode(p, wallet, venue) {
  const key =
    venue === 'perp' || wallet === 'futures'
      ? 'perp'
      : String(wallet).split(':')[0] === 'margin'
        ? 'margin'
        : 'spot'
  return p?.scopes ? p.scopes[key] : p?.mode
}
const feeNumber = (n) =>
  typeof n === 'string' && /^(0|[1-9]\d{0,9})(\.\d{1,8})?$/.test(n) && new Units(n).lte('1000000000')
export function previewInput(review, profile) {
  const exit = !!(review?.trade && review?.request)
  const b = exit
    ? {
        side: review.trade.side,
        symbol: review.request.symbol,
        wallet: 'margin',
        venue: 'spot',
        type: 'market'
      }
    : review?.body
  if (!review?.owner || profile?.user?.id !== review.owner || !b) return null
  const market = b.venue === 'perp' ? 'perp' : String(b.wallet).startsWith('margin') ? 'margin' : 'spot'
  const pref = exit ? review.xlan : profile.xlanPreference
  const mode = xlanMarketMode(pref, b.wallet, b.venue)
  const bnb = exit
    ? review.bnb
    : market === 'perp'
      ? profile.bnbFeePreference?.futures
      : profile.bnbFeePreference
  if (!pref || !seq(pref.revision) || !['earn', 'auto'].includes(mode) || bnb?.enabled !== false) return null
  if (!validHoldingRule(pref.holdingRule)) return null
  const result = { mode, market, revision: pref.revision, owner: review.owner }
  if (pref.holdingRule && pref.holdingRule !== 'off') {
    result.holdingRule = pref.holdingRule
    result.reserve = pref.reserve
  }
  if (review.condition || b.intent === 'close' || b.quoteOrderQty || b.kind === 'balance_order') return result
  const asset = market !== 'perp' && b.side === 'buy' ? b.symbol : 'USDT'
  if (!exit && asset !== review.fees?.asset) return result
  const maker = b.type === 'market' || ['IOC', 'FOK'].includes(b.timeInForce) ? '0' : review.fees?.maker
  const taker = exit
    ? review.trade.fee
    : b.type === 'limit_maker' || b.timeInForce === 'GTX'
      ? '0'
      : review.fees?.taker
  if (!feeNumber(maker) || !feeNumber(taker) || (maker === '0' && taker === '0')) return null
  return { ...result, asset, input: { market, side: b.side, symbol: b.symbol, maker, taker } }
}

// The amounts are indicative scenarios, never inputs to the order request.
export function checkProjection(context, q) {
  const p = context?.input
  if (
    !p ||
    !q ||
    q.owner !== context.owner ||
    q.revision !== context.revision ||
    q.mode !== context.mode ||
    q.market !== p.market ||
    q.symbol !== p.symbol ||
    q.side !== p.side ||
    q.asset !== context.asset ||
    q.bnb !== false ||
    !feeNumber(q.rate) ||
    !money(q.spendable) ||
    !Number.isSafeInteger(q.serverMs) ||
    q.serverMs <= 0 ||
    q.resetMs !== (Math.floor((q.serverMs + 28800000) / 86400000) + 1) * 86400000 - 28800000
  )
    return null
  if (
    q.asset === 'USDT'
      ? q.rate !== '1' || q.observedMs !== 0
      : q.rate !== '0' &&
        (!Number.isSafeInteger(q.observedMs) ||
          q.observedMs > q.serverMs ||
          q.serverMs - q.observedMs > 90000)
  )
    return null
  if (!context.holdingRule && q.holding != null) return null
  const lines = []
  for (const k of ['maker', 'taker']) {
    const row = q[k]
    if (p[k] === '0') {
      if (row !== null) return null
      continue
    }
    if (
      !row ||
      row.paid !== p[k] ||
      !feeNumber(row.refund) ||
      typeof row.delta !== 'string' ||
      !money(row.delta.replace(/^-/, '')) ||
      ![null, ...Object.keys(limits)].includes(row.limitedBy) ||
      (context.holdingRule
        ? !holdings.valid(
            q.holding,
            context.holdingRule,
            q.holding?.free,
            q.holding?.locked,
            context.reserve,
            q.dailyRemaining,
            q.spendable,
            row.limitedBy
          )
        : row.limitedBy === 'holding')
    )
      return null
    const paid = new Units(p[k]),
      delta = new Units(row.delta),
      rate = new Units(q.rate)
    const maxRefund = paid.div(5).toDP(8, Decimal.ROUND_DOWN)
    const expected =
      q.mode === 'auto' && rate.gt(0)
        ? Units.min(maxRefund, new Units(q.spendable).div(rate).toDP(8, Decimal.ROUND_DOWN))
        : new Units(0)
    if (
      !expected.eq(row.refund) ||
      (context.holdingRule && !holdings.discount(row, q.spendable, q.mode, q.rate))
    )
      return null
    if (row.state === 'spent') {
      if (
        !expected.gt(0) ||
        !delta.negated().eq(expected.mul(rate).toDP(8, Decimal.ROUND_UP)) ||
        delta.negated().gt(q.spendable)
      )
        return null
    } else if (row.state === 'earned') {
      if (expected.gt(0) || !delta.gt(0) || delta.gt(paid.mul(rate).div(20))) return null
    } else if (
      !['dust', 'cap', 'price'].includes(row.state) ||
      !delta.isZero() ||
      !expected.isZero() ||
      (row.state === 'price') !== rate.isZero()
    )
      return null
    lines.push({ label: k === 'maker' ? '挂单' : '吃单', ...row })
  }
  return lines
}
