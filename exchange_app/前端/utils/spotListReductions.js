import Decimal from 'decimal.js'
import { orderAmount } from './orderTicket.js'
import { quantityStep, venueSymbols } from './venueMarkets.js'

const Money = Decimal.clone({ precision: 80 })
const amount = (v) => typeof v === 'string' && /^(?:0|[1-9]\d{0,18})(?:\.\d{1,8})?$/.test(v)
const serial = (v) => typeof v === 'string' && /^(?:0|[1-9]\d{0,18})$/.test(v)
const positiveId = (v) => serial(v) && v !== '0'
const uuid = (v) => typeof v === 'string' && /^[a-f\d]{8}(?:-[a-f\d]{4}){3}-[a-f\d]{12}$/.test(v)

function validTerms(t) {
  if (
    !t ||
    !serial(t.revision) ||
    !serial(t.orderRevision) ||
    !venueSymbols.spot.includes(t.symbol) ||
    !['spot', 'margin:' + t.symbol].includes(t.wallet) ||
    !['buy', 'sell'].includes(t.side) ||
    !['price', 'quantity', 'remaining', 'prevented', 'filled', 'reserve', 'borrowed'].every((k) =>
      amount(t[k])
    ) ||
    typeof t.repayOnCancel !== 'boolean' ||
    (t.lastFill !== null && !positiveId(t.lastFill))
  )
    return false
  const fixed = t.sizing === 'fixed',
    proceeds = t.sizing === 'proceeds'
  return (
    ['fixed', 'net', 'proceeds'].includes(t.sizing) &&
    (fixed || t.side === 'buy') &&
    (fixed ? amount(t.pendingQuantity) && new Money(t.pendingQuantity).gt(0) : t.pendingQuantity === null) &&
    (proceeds
      ? amount(t.lockedProceeds) &&
        t.wallet === 'spot' &&
        t.side === 'buy' &&
        new Money(t.lockedProceeds).lte(t.filled)
      : t.lockedProceeds === null) &&
    new Money(t.price).gt(0) &&
    new Money(t.remaining).gt(0) &&
    new Money(t.borrowed).lte(t.reserve) &&
    new Money(t.remaining).plus(t.filled).plus(t.prevented).eq(t.quantity) &&
    (t.lastFill === null) === new Money(t.filled).isZero()
  )
}

export function validListTerms(row) {
  if (!row || typeof row !== 'object') return false
  if (!row.reductionTerms) return row.state !== 'waiting' || row.listRevision === undefined
  const t = row.reductionTerms,
    order = row.working
  return (
    validTerms(t) &&
    row.state === 'waiting' &&
    order?.state === 'open' &&
    t.revision === row.listRevision &&
    t.symbol === row.symbol &&
    t.wallet === row.wallet &&
    t.sizing === row.sizing &&
    t.pendingQuantity === row.specified &&
    t.lockedProceeds === (row.proceeds?.held ?? null) &&
    ['side', 'price', 'quantity', 'remaining', 'filled', 'prevented'].every((k) => t[k] === order[k])
  )
}

const grossRelease = (t, leg, next) =>
  leg === 'pending'
    ? new Money(0)
    : new Money(t.reserve).minus(
        t.side === 'buy' ? next.times(t.price).toDecimalPlaces(8, Money.ROUND_DOWN) : next
      )

export function listReductionPreview(row, leg, raw) {
  if (!uuid(row?.id) || !row.reductionTerms || !validListTerms(row)) throw Error('请重新读取当前组合委托')
  const t = row.reductionTerms
  if (!['working', 'pending'].includes(leg) || (leg === 'pending' && t.sizing !== 'fixed'))
    throw Error('后续数量将在主单全成时按成交所得计算')
  const next = orderAmount(raw, quantityStep('spot', row.symbol), '新数量')
  const old = leg === 'working' ? t.remaining : t.pendingQuantity
  if (next.gte(old)) throw Error('新数量须小于当前数量')
  const total = new Money(t.quantity).minus(t.remaining).plus(next)
  if (leg === 'working' && total.times(t.price).lt(5)) throw Error('修改后主单金额须至少 5 USDT')
  if (leg === 'pending') {
    for (const term of [row.takeProfit, row.stopLoss].filter(Boolean)) {
      const price = term.price ?? (term.execution === 'maker' ? null : (term.trigger ?? t.price))
      if (price != null && next.times(price).lt(5)) throw Error('修改后每侧执行金额须至少 5 USDT')
    }
  }
  const released = grossRelease(t, leg, next)
  if (released.lt(0)) throw Error('请刷新主单冻结金额')
  return {
    body: { kind: 'reduce_spot_list', id: row.id, leg, remaining: next.toFixed(), expected: { ...t } },
    old,
    released: released.toFixed(),
    asset: t.side === 'buy' ? 'USDT' : row.symbol,
    workingTotal: leg === 'working' ? total.toFixed() : t.quantity
  }
}

export function validListReduction(r, body) {
  if (
    r?.kind !== 'reduce_spot_list' ||
    !uuid(r.id) ||
    !uuid(r.owner) ||
    !positiveId(r.revision) ||
    !validTerms(r.before) ||
    !Number.isSafeInteger(r.createdMs) ||
    r.createdMs <= 0 ||
    r.before.symbol !== r.symbol ||
    r.before.wallet !== r.wallet ||
    !['working', 'pending'].includes(r.leg) ||
    ![r.remaining, r.released, r.repaid, r.available].every(amount)
  )
    return false
  const t = r.before,
    working = r.leg === 'working',
    old = working ? t.remaining : t.pendingQuantity,
    n = new Money(r.remaining)
  if (
    !old ||
    n.lte(0) ||
    n.gte(old) ||
    !n.mod(quantityStep('spot', r.symbol)).isZero() ||
    new Money(r.revision).lte(t.revision) ||
    r.asset !== (t.side === 'buy' ? 'USDT' : r.symbol) ||
    !grossRelease(t, r.leg, n).eq(r.released) ||
    !new Money(r.available).plus(r.repaid).eq(r.released) ||
    (working ? !positiveId(r.amendment) : r.amendment !== null) ||
    (new Money(r.released).isZero() ? r.movement !== null : !positiveId(r.movement)) ||
    (new Money(r.repaid).isZero()
      ? r.repayment !== null
      : !uuid(r.repayment) || !t.repayOnCancel || !working || t.wallet === 'spot')
  )
    return false
  const creditCap = Money.max(0, new Money(t.borrowed).minus(new Money(t.reserve).minus(r.released)))
  if (new Money(r.repaid).gt(creditCap)) return false
  return (
    !body ||
    (body.kind === r.kind &&
      body.id === r.id &&
      body.leg === r.leg &&
      body.remaining === r.remaining &&
      Object.keys(t).length === Object.keys(body.expected || {}).length &&
      Object.keys(t).every((k) => t[k] === body.expected?.[k]))
  )
}

export function matchesListMovement(receipt, flow, owner) {
  const link = flow?.listReduction
  if (
    !link ||
    receipt?.owner !== owner ||
    receipt.id !== link.order ||
    receipt.revision !== link.revision ||
    receipt.wallet !== flow.wallet ||
    receipt.asset !== flow.asset ||
    !validListReduction(receipt)
  )
    return false
  if (flow.reason === '改单退回多余冻结')
    return (
      receipt.movement === flow.seq &&
      receipt.id === flow.ref &&
      flow.free_delta === receipt.released &&
      flow.held_delta === '-' + receipt.released
    )
  return (
    flow.reason === '逐仓还款' &&
    !!receipt.repayment &&
    receipt.repayment === flow.ref &&
    flow.free_delta === '-' + receipt.repaid &&
    flow.held_delta === '0'
  )
}
