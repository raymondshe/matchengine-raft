import { quantityStep } from './venueMarkets.js'
import Decimal from 'decimal.js'
import {spotPegTerms,pegPolicyAllowed,validSpotPeg} from './spotPeg.js'
import { priceMatchTerms, validPricing } from './priceMatch.js'
const Money = Decimal.clone({ precision: 80 })
const decimal = (v) => typeof v === 'string' && v.length <= 32 && /^(?:\d+|\d*\.\d{1,8})$/.test(v)
const revision = (v) => typeof v === 'string' && /^(?:0|[1-9]\d{0,18})$/.test(v)
const positive = (v) => decimal(v) && new Money(v).gt(0) && new Money(v).lte(1000000000)
export const amendMethods = { keep: '减量保留排队', replace: '撤旧换新', requeue: '保留编号并重新排队' }
export function sameOrder(a, b) {
  return (
    !!a &&
    !!b &&
    [
      'id',
      'uid',
      'wallet',
      'venue',
      'symbol',
      'side',
      'intent',
      'contract_id',
      'edit_revision',
      'price',
      'quantity',
      'remaining',
      'kind',
      'state'
    ].every((k) => a[k] === b[k])
  )
}
function checked(raw, step, label) {
  const value = String(raw ?? '').trim()
  if (!positive(value) || !new Money(value).mod(step).isZero())
    throw Error(label + '须为 ' + step + ' 的正整数倍')
  return new Money(value)
}
export function reviewAmendment(old, current, newPrice, newLeft, mode='', peg=null) {
  if (
    !sameOrder(old, current) ||
    old.state !== 'open' ||
    old.kind !== 'limit' ||
    !revision(old.edit_revision)
  )
    throw Error('委托已变化，请读取最新委托后重新核对')
  const price = checked(newPrice, '0.01', '价格'),
    left = checked(newLeft, quantityStep(old.venue,old.symbol), '剩余数量')
  if (mode && (old.venue!=='perp' || !priceMatchTerms(mode))) throw Error('盘口取价仅支持合约限价委托')
  if (peg && (old.venue!=='spot' || mode || !pegPolicyAllowed(peg.pegPriceType,old.time_in_force || 'GTC'))) throw Error('不能按所选现货档位修改这笔委托')
  if (!mode && !peg && price.eq(old.price) && left.eq(old.remaining)) throw Error('价格和剩余数量没有变化')
  const method =
    old.venue === 'perp' ? 'requeue' : !peg && price.eq(old.price) && left.lt(old.remaining) ? 'keep' : 'replace'
  const preventedBefore=new Money(old.stp_prevented ?? '0')
  const filledBefore = new Money(old.quantity).minus(old.remaining).minus(preventedBefore)
  const total = method === 'replace' ? left : filledBefore.plus(left).plus(preventedBefore)
  if (total.gt(1000000000)) throw Error('修改后总数量超出范围')
  if (old.intent !== 'close' && total.times(price).lt(5)) throw Error('最小委托金额为 5 USDT')
  const reserve =
    old.intent === 'close'
      ? new Money(0)
      : old.venue === 'perp'
        ? price.times(left).div(old.lev).toDecimalPlaces(8, Money.ROUND_CEIL)
        : old.side === 'buy'
          ? price.times(left)
          : left
  return {
    method,
    filledBefore: filledBefore.toFixed(),
    quantity: total.toFixed(),
    reserve: reserve.toFixed(),
    asset: old.venue === 'perp' || old.side === 'buy' ? 'USDT' : old.symbol,
    change: reserve.minus(old.reserve).toFixed(),
    command: {
      kind: peg?'spot_peg_amend':'amend_order',
      id: old.id,
      venue: old.venue,
      symbol: old.symbol,
      wallet: old.wallet,
      expected: {
        revision: old.edit_revision,
        price: old.price,
        remaining: old.remaining,
        quantity: old.quantity
      },
      ...(peg ? spotPegTerms(peg.pegPriceType,peg.pegOffsetValue+1) : mode ? {priceMatch:mode} : {price:price.toFixed()}),
      remaining: left.toFixed()
    }
  }
}
export function validAmendment(r) {
  if (
    !r ||
    !revision(r.revision) ||
    r.revision === '0' ||
    !['keep', 'replace', 'requeue'].includes(r.method) ||
    !Number.isSafeInteger(r.createdMs) ||
    typeof r.id !== 'string' ||
    !r.id ||
    typeof r.originalId !== 'string' ||
    !r.originalId ||
    !['spot', 'perp'].includes(r.venue) ||
    !['buy', 'sell'].includes(r.side) ||
    !['open', 'close'].includes(r.intent) ||
    !(['open', 'filled', 'cancelled','expired_in_match'].includes(r.state) || (r.state==='expired' && r.timeInForce==='GTD')) ||
    typeof r.symbol !== 'string' ||
    !(r.venue === 'perp' ? r.wallet === 'futures' : ['spot', 'margin:' + r.symbol].includes(r.wallet))
  )
    return false
  if (r.timeInForce==='GTD' && (!Number.isSafeInteger(r.goodTillDate) || r.goodTillDate>=253402300799000 ||
      r.goodTillDate<=0 || r.goodTillDate%1000!==0)) return false
  if(r.spotPeg!=null && (r.venue!=='spot' || r.method!=='replace' || !validSpotPeg(r.spotPeg,r.symbol,r.side) || r.spotPeg.peggedPrice!==r.price || !pegPolicyAllowed(r.spotPeg.pegPriceType,r.timeInForce || 'GTC')))return false
  if(r.pricing && (r.venue!=='perp' || r.pricing.price!==r.price || !validPricing(r.pricing,r.symbol,r.side,r.pricing.priceMatch))) return false
  if (
    !['price', 'oldPrice', 'oldTotal', 'oldRemaining', 'requestedRemaining', 'quantity'].every((k) =>
      positive(r[k])
    ) ||
    !['filled', 'remaining', 'filledBefore', 'reserveBefore', 'reserveAfter'].every((k) => decimal(r[k]))
  )
    return false
  return (
    (r.fillDetails === undefined || (r.fillDetails === true && positive(r.filled))) &&
    (r.id === r.originalId) === (r.method !== 'replace') &&
    decimal(r.preventedQuantity ?? '0') && decimal(r.preventedBefore ?? '0') &&
    new Money(r.filled).plus(r.remaining).plus(r.preventedQuantity ?? '0').eq(r.requestedRemaining) &&
    new Money(r.oldRemaining).plus(r.filledBefore).plus(r.preventedBefore ?? '0').eq(r.oldTotal) &&
    new Money(r.quantity).eq(
      new Money(r.requestedRemaining).plus(r.method === 'replace' ? 0 : new Money(r.filledBefore).plus(r.preventedBefore ?? '0'))
    )
  )
}
