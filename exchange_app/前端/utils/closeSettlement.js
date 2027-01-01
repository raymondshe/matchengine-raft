import { reviewModel } from '../../shared/security/exit-review.js'
import Decimal from 'decimal.js'
import { validFeeRates } from './tradeFees.js'
import { venueSymbols } from './venueMarkets.js'

const Amount = Decimal.clone({ precision: 80 })
export const validReview = reviewModel(Amount)
const unsigned = value => typeof value === 'string' && value.length <= 60 && /^(0|[1-9]\d*)(\.\d{1,8})?$/.test(value)
const signed = value => typeof value === 'string' && unsigned(value.startsWith('-') ? value.slice(1) : value)
const positive = value => unsigned(value) && new Amount(value).gt(0)
const id = value => typeof value === 'string' && /^[1-9]\d{0,18}$/.test(value)
const uuid = value => typeof value === 'string' && /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(value)
const timestamp = value => Number.isSafeInteger(value) && value > 0
const count = value => value === '0' || id(value)
export const depthOutcomes = {
  filled: '当前盘口可全部成交',
  cancel_remainder: '预计撤回未成交余量',
  rest_remainder: '预计剩余数量继续挂单',
  fok_expired: '深度不足，整单预计到期',
  no_liquidity: '保护价内没有可成交对手单',
  maker_rejected: '会立即成交，只挂单预计被拒',
  risk_rejected: '预计触及维持保证金线',
  self_prevented: '预计触发自成交保护',
  scan_limit: '已达试算笔数上限，余量待确认'
}
export function validCloseDepth(d, requested, side) {
  if (!d || !Object.prototype.hasOwnProperty.call(depthOutcomes,d.outcome) || !positive(requested) || !['sell','buy'].includes(side) ||
      !timestamp(d.atMs) || !count(d.bookRevision) || !validFeeRates(d.feeSchedule) ||
      !Number.isSafeInteger(d.levelCount) || d.levelCount < 0 || !Number.isSafeInteger(d.scanLimit) ||
      d.scanLimit < 1 || d.levelCount > d.scanLimit || !Array.isArray(d.levels) || d.levels.length !== Math.min(d.levelCount,20) ||
      ![d.quantity,d.unfilled,d.margin,d.feeDue,d.quoteAmount].every(unsigned) ||
      ![d.realizedPnl,d.netAtQuotedFee].every(signed)) return false
  const quantity = new Amount(d.quantity)
  if (!quantity.plus(d.unfilled).eq(requested) || (quantity.isZero() ? d.averagePrice!==null || d.levelCount!==0 : !positive(d.averagePrice) || d.levelCount===0) ||
      !new Amount(d.margin).plus(d.realizedPnl).minus(d.feeDue).eq(d.netAtQuotedFee) ||
      !new Amount(d.quoteAmount).times(d.feeSchedule.takerPpm).div(1_000_000).toDecimalPlaces(8,Decimal.ROUND_DOWN).eq(d.feeDue) ||
      (d.outcome==='filled') !== new Amount(d.unfilled).isZero()) return false
  let last, shown = new Amount(0)
  for (const level of d.levels) {
    if (!level || !positive(level.price) || !positive(level.quantity)) return false
    const price = new Amount(level.price)
    if (last && (side==='sell' ? price.gte(last) : price.lte(last))) return false
    last = price
    shown = shown.plus(level.quantity)
  }
  return d.levelCount===d.levels.length ? shown.eq(quantity) : shown.lt(quantity)
}
function validCash(r) {
  return (r.bnbFee===undefined || positive(r.bnbFee)) && [r.margin,r.fee,r.waived,r.insurance].every(unsigned) && [r.realizedPnl,r.walletChange].every(signed) &&
    new Amount(r.margin).plus(r.realizedPnl).plus(r.insurance).minus(r.fee).eq(r.walletChange)
}
export function validCloseTotals(r, filled) {
  if (!r || r.asset!=='USDT' || !count(r.count) || ![filled,r.quantity,r.unlinked].every(unsigned) || !validCash(r)) return false
  const quantity = new Amount(r.quantity)
  return quantity.plus(r.unlinked).eq(filled) && r.complete === new Amount(r.unlinked).isZero() &&
    (r.count==='0' ? quantity.isZero() && r.averagePrice===null : quantity.gt(0) && positive(r.averagePrice))
}
export function validCloseRow(r) {
  return !!r && [r.seq,r.fill].every(id) && [r.order,r.contract,r.settledContract].every(uuid) &&
    venueSymbols.perp.includes(r.symbol) && ['long','short'].includes(r.side) && ['settled','liquidated'].includes(r.state) &&
    ['maker','taker'].includes(r.role) && timestamp(r.atMs) && [r.entry,r.price,r.quantity].every(positive) && validCash(r) &&
    (new Amount(r.realizedPnl).isZero() ? r.pnlMovement===null : id(r.pnlMovement)) &&
    (new Amount(r.margin).plus(r.realizedPnl).isZero() ? r.returnMovement===null : id(r.returnMovement))
}
