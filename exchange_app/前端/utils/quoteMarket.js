// The user authorizes a quote amount; base sizing belongs to the matching engine.
import Decimal from 'decimal.js'
import { quantityStep } from './venueMarkets.js'
import { validFeeRates } from './tradeFees.js'

const Money = Decimal.clone({ precision: 80 })
const money = s => typeof s === 'string' && /^(0|[1-9]\d{0,18})(\.\d{1,8})?$/.test(s)
const seq = s => typeof s === 'string' && /^[1-9]\d{0,18}$/.test(s)
const amount = s => new Money(s)
const inLots = (v, step) => amount(v).mod(step).isZero()
export const quoteOutcomes = {
  target: '已达目标金额', step: '余款不足一个数量步长', liquidity: '保护价内深度不足',
  prevention: '自成交保护', sized: '已达到本单确定的币数量'
}
const knownOutcome = key => Object.prototype.hasOwnProperty.call(quoteOutcomes, key)
const time = n => Number.isSafeInteger(n) && n > 0
export function quotePreviewBody(body) {
  const keys = ['venue','symbol','side','type','price','quoteOrderQty','wallet','selfTradePreventionMode','sideEffectType','autoRepayAtCancel']
  return Object.fromEntries(keys.filter(k => body[k] !== undefined).map(k => [k, body[k]]))
}
export function readQuotePreview(q, body, owner) {
  const fail = () => { throw Error('按金额市价试算与当前委托不符，请重新核对') }
  const buy = body.side === 'buy', coin = body.symbol, step = quantityStep('spot', coin)
  const wallet = body.wallet === 'margin' ? 'margin:' + coin : body.wallet
  if (!q || !owner || body.type !== 'market' || body.venue !== 'spot' || body.quantity != null ||
      q.owner !== owner || q.side !== body.side || q.symbol !== coin || q.wallet !== wallet ||
      q.requested !== body.quoteOrderQty || q.price !== body.price || q.mode !== (body.selfTradePreventionMode || 'EXPIRE_MAKER') ||
      q.effect !== (body.sideEffectType || 'NO_SIDE_EFFECT') || q.lockAsset !== (buy?'USDT':coin) ||
      q.feeAsset !== (buy?coin:'USDT') || !knownOutcome(q.outcome) || !validFeeRates(q.feeSchedule) || !time(q.atMs) ||
      !['requested','price','sizedBase','base','gross','unfilled','preventedQuote','fee','net','locked','available','shortfall'].every(k => money(q[k])) ||
      !Number.isSafeInteger(q.levelCount) || q.levelCount < 0 || !Array.isArray(q.levels) || q.levels.length !== Math.min(12, q.levelCount)) fail()
  const gross = amount(q.gross), base = amount(q.base), target = amount(q.requested), basis = buy ? base : gross
  if (target.lt(5) || !inLots(q.base,step) || !inLots(q.sizedBase,step) || base.gt(q.sizedBase)) fail()
  if (!gross.plus(q.unfilled).eq(target) || amount(q.preventedQuote).gt(q.unfilled) ||
      (q.outcome === 'target') !== gross.eq(target) || !amount(q.locked).eq(buy?target:q.sizedBase) ||
      !Money.max(0,amount(q.locked).minus(q.available)).eq(q.shortfall) ||
      !basis.times(q.feeSchedule.takerPpm).div(1000000).toDecimalPlaces(8,Money.ROUND_DOWN).eq(q.fee) ||
      !basis.minus(q.fee).eq(q.net)) fail()
  let last = null, seenBase = amount(0), seenGross = amount(0)
  for (const level of q.levels) {
    if (!level || !money(level.price) || !money(level.quantity)) fail()
    const px = amount(level.price), qty = amount(level.quantity)
    if (!px.gt(0) || !qty.gt(0) || !inLots(qty,step) || !inLots(px,'0.01') ||
        (buy ? px.gt(body.price) || (last && px.lte(last)) : px.lt(body.price) || (last && px.gte(last)))) fail()
    last = px; seenBase = seenBase.plus(qty); seenGross = seenGross.plus(qty.times(px))
  }
  if (q.levelCount <= 12 ? !seenBase.eq(base) || !seenGross.eq(gross) : seenBase.gte(base) || seenGross.gte(gross)) fail()
  return q
}
export function validQuoteReceipt(q, symbol, side) {
  if (!q || !['buy','sell'].includes(side) || q.asset !== 'USDT' || q.feeAsset !== (side === 'buy'?symbol:'USDT') ||
      !knownOutcome(q.outcome) || !time(q.atMs) || !seq(q.holdMovement) ||
      !['requested','sizedBase','estimatedBase','estimatedQuote','gross','baseFilled','unfilled','preventedQuote','fee','net','returned'].every(k => money(q[k]))) return false
  const target = amount(q.requested), gross = amount(q.gross), sized = amount(q.sizedBase), step = quantityStep('spot',symbol)
  const basis = side === 'buy' ? amount(q.baseFilled) : gross
  return target.gte(5) && sized.gt(0) && inLots(sized,step) && inLots(q.baseFilled,step) && inLots(q.estimatedBase,step) &&
    gross.plus(q.unfilled).eq(target) && gross.isZero() === amount(q.baseFilled).isZero() &&
    amount(q.preventedQuote).lte(q.unfilled) && amount(q.estimatedQuote).lte(target) && amount(q.estimatedBase).lte(sized) &&
    amount(q.baseFilled).lte(sized) && (q.outcome === 'target') === gross.eq(target) && basis.minus(q.fee).eq(q.net) &&
    (amount(q.returned).isZero() ? q.returnMovement === null : seq(q.returnMovement) && q.returnMovement !== q.holdMovement) &&
    amount(q.returned).lte(side === 'buy' ? q.unfilled : sized.minus(q.baseFilled)) &&
    (q.maxSellQuantity === null || (side === 'sell' && money(q.maxSellQuantity) && inLots(q.maxSellQuantity,step) && sized.lte(q.maxSellQuantity)))
}
