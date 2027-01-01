import Decimal from 'decimal.js'
import {validCloseRow} from './closeSettlement.js'
import {validFillFee} from './tradeFees.js'

// Keep the exact decimal fields separate from the floating-point values used by the drawing library.
const Amount = Decimal.clone({ precision: 96, rounding: Decimal.ROUND_HALF_UP })
const amountText = (value) =>
  typeof value === 'string' && value.length <= 80 && /^\d+(\.\d+)?$/.test(value)

export function validExecutionSummary(summary, filled) {
  if (!summary || summary.quoteAsset!=='USDT' || summary.quantity!==filled || typeof summary.count!=='string' ||
      !/^(?:0|[1-9]\d{0,18})$/.test(summary.count) || ![filled,summary.quoteAmount].every(amountText)) return false
  if (summary.count==='0') return filled==='0' && summary.quoteAmount==='0' && summary.averagePrice===null
  return new Amount(filled).gt(0) && amountText(summary.averagePrice) &&
    new Amount(summary.averagePrice).gt(0) && new Amount(summary.averagePrice).decimalPlaces()<=8
}

export function validOrderFill(row) {
  if (!row || typeof row.seq !== 'string' || !/^[1-9]\d{0,18}$/.test(row.seq) ||
      !Number.isSafeInteger(row.atMs) || row.atMs < 0 ||
      ![null, 'maker', 'taker'].includes(row.role)) return false
  if (row.settlement!=null) {
    const s = row.settlement
    const discount = row.commission?.bnbDiscount
    const futuresBnb = discount?.wallet==='futures' && discount.state==='applied'
    const nativeFee = futuresBnb ? discount.usdtPaid : row.commission?.paid ?? '0'
    if (!validCloseRow(s) || s.fill!==row.seq || s.price!==row.price || s.quantity!==row.quantity || s.atMs!==row.atMs ||
        s.role!==row.role || s.fee!==nativeFee || (s.bnbFee ?? '0')!==(futuresBnb ? discount.quotedBnb : '0') || s.waived!==(row.commission?.waived ?? '0')) return false
  }
  if(row.commission!=null && !validFillFee(row.commission))return false
  const values = [row.price, row.quantity, row.amount]
  if (!values.every(v => amountText(v) && /^\d+(\.\d{1,8})?$/.test(v))) return false
  const price = new Amount(row.price)
  const quantity = new Amount(row.quantity)
  return price.gt(0) && quantity.gt(0) &&
    price.times(quantity).toDecimalPlaces(8, Decimal.ROUND_DOWN).eq(row.amount)
}

export function executionTimePattern(row) {
  return row.precision === 'ms' || row.atMs % 1000 !== 0 ? 'YYYY-MM-DD HH:mm:ss.SSS' : 'YYYY-MM-DD HH:mm:ss'
}

export function readTradeActivity(raw, baseVolume) {
  if (!raw || typeof raw !== 'object') return null
  const base = raw.baseVolume ?? baseVolume
  if (
    !amountText(base) ||
    !amountText(raw.quoteVolume) ||
    typeof raw.trades !== 'string' ||
    raw.trades.length > 24 ||
    !/^\d+$/.test(raw.trades)
  )
    return null
  const zero = new Amount(base).isZero()
  if (new Amount(raw.trades).isZero() !== zero || (zero && !new Amount(raw.quoteVolume).isZero()))
    return null
  const result = { baseVolume: base, quoteVolume: raw.quoteVolume, trades: raw.trades }
  if (
    amountText(raw.takerBuyVolume) &&
    amountText(raw.takerBuyQuoteVolume) &&
    new Amount(raw.takerBuyVolume).lte(base) &&
    new Amount(raw.takerBuyQuoteVolume).lte(raw.quoteVolume)
  ) {
    result.takerBuyVolume = raw.takerBuyVolume
    result.takerBuyQuoteVolume = raw.takerBuyQuoteVolume
  }
  return result
}

export function rangeTradeActivity(rows, from, to) {
  if (from >= to) return null
  let base = new Amount(0),
    quote = new Amount(0),
    trades = new Amount(0)
  let buyBase = new Amount(0),
    buyQuote = new Amount(0),
    sidesKnown = true
  for (let i = from; i < to; i++) {
    const a = rows[i].activity
    if (!a) return null
    base = base.plus(a.baseVolume)
    quote = quote.plus(a.quoteVolume)
    trades = trades.plus(a.trades)
    if (a.takerBuyVolume === undefined) sidesKnown = false
    else if (sidesKnown) {
      buyBase = buyBase.plus(a.takerBuyVolume)
      buyQuote = buyQuote.plus(a.takerBuyQuoteVolume)
    }
  }
  const result = { baseVolume: base.toFixed(), quoteVolume: quote.toFixed(), trades: trades.toFixed() }
  if (sidesKnown) {
    result.takerBuyVolume = buyBase.toFixed()
    result.takerBuyQuoteVolume = buyQuote.toFixed()
  }
  return result
}

export function formatTradeAmount(value, digits) {
  if (value == null || value === '') return '—'
  const fixed = new Amount(value).toFixed(digits)
  const [whole, fraction] = fixed.split('.')
  return whole.replace(/\B(?=(\d{3})+(?!\d))/g, ',') + (fraction ? '.' + fraction : '')
}

export function tradeAverage(activity, digits) {
  if (!activity || new Amount(activity.baseVolume).isZero()) return '—'
  return formatTradeAmount(new Amount(activity.quoteVolume).div(activity.baseVolume), digits)
}

export function aggressorSplit(activity, byQuote) {
  if (!activity || activity.takerBuyVolume === undefined) return null
  const total = new Amount(byQuote ? activity.quoteVolume : activity.baseVolume)
  const buy = new Amount(byQuote ? activity.takerBuyQuoteVolume : activity.takerBuyVolume)
  const percent = total.isZero() ? null : buy.times(100).div(total).toDecimalPlaces(2)
  return {
    buy: formatTradeAmount(buy),
    sell: formatTradeAmount(total.minus(buy)),
    buyPercent: percent?.toFixed(2) ?? null,
    sellPercent: percent ? new Amount(100).minus(percent).toFixed(2) : null
  }
}

export function candleMovement(row, digits) {
  const open = new Amount(row[1])
  const change = new Amount(row[4]).minus(open)
  const range = new Amount(row[2]).minus(row[3])
  return {
    change: change.toNumber(),
    amount: (change.gt(0) ? '+' : '') + formatTradeAmount(change, digits),
    amplitude: range.times(100).div(open).toNumber()
  }
}
