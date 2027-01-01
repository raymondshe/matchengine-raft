import {marginSymbol,venueSymbols} from './venueMarkets.js'
import {matchesTrailAck} from './spotTrailing.js'
import Decimal from 'decimal.js'
import {samePegTerms,validSpotPeg,hasPegLeg} from './spotPeg.js'
import { canBorrow, marginEffects } from './marginCredit.js'

const Amount = Decimal.clone({ precision: 64 })
const zero = new Amount(0)
function amount(value) {
  if (typeof value !== 'string' || !/^(?:\d+(?:\.\d{0,8})?|\.\d{1,8})$/.test(value))
    throw Error('借款金额须为非负数，最多八位小数')
  return new Amount(value)
}
export function creditDraft(terms) {
  return {
    effect: terms?.sideEffectType || 'NO_SIDE_EFFECT',
    autoRepayAtCancel: terms?.autoRepayAtCancel ?? true,
    maxBorrow: terms?.maxBorrow ?? ''
  }
}
export function conditionCredit(ticket, draft, { available = '0', account, original, pending = false } = {}) {
  const effect = draft.effect
  if (!Object.prototype.hasOwnProperty.call(marginEffects, effect)) throw Error('请选择逐仓借还方式')
  const total = amount(ticket.reserved),
    coin = ticket.asset
  const previous = original?.marginCredit
  let returned = amount(original?.reserved || '0'),
    repaid = zero
  if (previous && previous.autoRepayAtCancel && amount(previous.openPrincipal).gt(0)) {
    repaid = Amount.min(
      amount(previous.borrowReserve),
      amount(previous.openPrincipal).plus(amount(account?.assets?.[coin]?.interest || '0'))
    )
    returned = returned.minus(repaid)
  }
  const needed = Amount.max(0, total.minus(amount(available)).minus(returned))
  const body = { sideEffectType: effect }
  if (canBorrow(effect)) {
    if (typeof draft.maxBorrow !== 'string') throw Error('请核对借款上限')
    const entered = draft.maxBorrow.trim()
    const cap = entered === '' ? (pending ? total : needed) : amount(entered)
    if (!pending && cap.lt(needed)) throw Error('借款上限低于这组条件所需的借款')
    if (!pending && needed.gt(0)) {
      if (!account?.fresh) throw Error('逐仓标记价待更新，请刷新后核对借款')
      if (needed.gt(amount(account.assets[coin].maxBorrow).plus(repaid)))
        throw Error('所需借款超过当前逐仓可借额度')
    }
    if (typeof draft.autoRepayAtCancel !== 'boolean') throw Error('请核对撤单还款设置')
    body.maxBorrow = cap.toFixed()
    body.autoRepayAtCancel = draft.autoRepayAtCancel
  } else if (!pending && needed.gt(0)) throw Error('逐仓可用余额不足')
  return { body, needed: needed.toFixed(), refunded: returned.toFixed(), repaid: repaid.toFixed() }
}
export function matchesMarginCondition(ack, body) {
  if (
    !ack ||
    !body ||
    ack.state !== 'armed' ||
    ack.asset !== (body.side === 'buy' ? 'USDT' : body.symbol) ||
    (ack.replaces ?? null) !== (body.replace ?? null)
  )
    return false
  try {
    if(!matchesTrailAck(body,ack.trailingLegs))return false
    if(hasPegLeg(body)!==!!ack.pegLegs || ['takeProfit','stopLoss'].some(k=>!samePegTerms(ack.pegLegs?.[k],body[k])))return false
    const maker=body.takeProfit?.execution==='maker' && body.takeProfit.pegPriceType
    if(maker ? !validSpotPeg(ack.makerPricing,body.symbol,body.side,body.takeProfit) || ack.makerPricing.submittedPrice!==body.takeProfit.price : ack.makerPricing!=null)return false
    const prices = [body.takeProfit, body.stopLoss].filter(Boolean).map(leg=>amount(leg.pegPriceType ? leg.execution==='maker'?ack.makerPricing.peggedPrice:leg.price || leg.trigger || (leg.trailingDelta?ack.referencePrice:null) : leg.price))
    if (
      !prices.length ||
      !amount(ack.reserved).eq(amount(body.quantity).times(body.side === 'buy' ? Amount.max(...prices) : 1))
    )
      return false
  } catch {
    return false
  }
  if (!body.sideEffectType || body.sideEffectType === 'NO_SIDE_EFFECT') return !ack.marginCredit
  const v = ack.marginCredit
  if (
    !v ||
    body.wallet !== 'margin' ||
    v.plan !== ack.id ||
    v.sideEffectType !== body.sideEffectType ||
    v.asset !== ack.asset ||
    v.initialReserve !== ack.reserved ||
    v.borrowReserve !== v.borrowed ||
    v.openPrincipal !== v.borrowed
  )
    return false
  try {
    const credit = amount(v.borrowed)
    if (
      credit.gt(amount(v.initialReserve)) ||
      (credit.gt(0)
        ? typeof v.borrowReference !== 'string' || !v.borrowReference
        : v.borrowReference !== null)
    )
      return false
    return canBorrow(v.sideEffectType)
      ? v.autoRepayAtCancel === body.autoRepayAtCancel &&
          v.maxBorrow === body.maxBorrow &&
          (v.maxBorrow == null || credit.lte(amount(v.maxBorrow)))
      : credit.isZero()
  } catch {
    return false
  }
}
export function validCreditEvent(e, plan, expected='ETH') {
  if (
    !e ||
    !/^[1-9]\d*$/.test(e.seq) ||
    !['borrow', 'repay'].includes(e.action) ||
    (!venueSymbols.margin.includes(expected) || (e.symbol??'ETH')!==expected || ![expected, 'USDT'].includes(e.asset))
  )
    return false
  try {
    if (
      !e.id ||
      !amount(e.amount).gt(0) ||
      !amount(e.amount).eq(amount(e.principal).plus(amount(e.interest)))
    )
      return false
    if (
      e.allocatedPrincipal != null &&
      (!amount(e.allocatedPrincipal).gt(0) ||
        amount(e.allocatedPrincipal).gt(amount(e.principal)) ||
        e.action !== 'repay')
    )
      return false
    if (e.plan !== plan && e.allocatedPrincipal == null) return false
    if (e.action === 'borrow')
      return e.source === 'condition' && amount(e.interest).isZero() && e.plan === plan && !e.fill
    if (!['fill', 'price_improvement'].includes(e.source)) return e.fill == null
    return (
      !!e.fill &&
      !!e.order &&
      /^[1-9]\d*$/.test(e.fill.seq) &&
      amount(e.fill.price).gt(0) &&
      amount(e.fill.quantity).gt(0) &&
      Number.isSafeInteger(e.fill.atMs) &&
      e.fill.atMs > 0
    )
  } catch {
    return false
  }
}
export function validFillRepayments(fill, order) {
  const rows = fill.marginRepayments
  if (rows === undefined) return true
  if (
    !marginSymbol(order.wallet) || (order.symbol && order.symbol!==marginSymbol(order.wallet)) ||
    !Array.isArray(rows) ||
    !rows.length ||
    rows.length > 2 ||
    new Set(rows.map((r) => r?.source)).size !== rows.length ||
    new Set(rows.map((r) => r?.id)).size !== rows.length
  )
    return false
  try {
    return rows.every((r) => {
      const proceeds = r.source === 'fill'
      const asset = (order.side === 'buy') === proceeds ? marginSymbol(order.wallet) : 'USDT'
      if (
        !r.id ||
        (!proceeds && r.source !== 'price_improvement') ||
        r.asset !== asset ||
        !amount(r.amount).gt(0) ||
        !amount(r.principal).plus(amount(r.interest)).eq(amount(r.amount))
      )
        return false
      const gross = amount(order.side === 'buy' ? fill.quantity : fill.amount)
      const fee = fill.commission?.asset === asset ? amount(fill.commission.paid) : zero
      return !proceeds || amount(r.amount).lte(gross.minus(fee))
    })
  } catch {
    return false
  }
}
