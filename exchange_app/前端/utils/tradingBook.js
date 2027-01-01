import Decimal from 'decimal.js'
import { localDepthSteps } from './marketDepth.js'

const Amount = Decimal.clone({ precision: 96 })
export const bookSettingsKey = 'venue-trading-book-v1'
export const bookOptions = {
  view: { both: '买卖双盘', asks: '仅卖盘', bids: '仅买盘' },
  rows: { 5: '5', 7: '7', 12: '12', 20: '20' },
  measure: { quantity: '本档数量', size: '累计数量', amount: '累计金额' }
}
export function bookSettings(input) {
  const setting = (field, fallback) =>
    Object.prototype.hasOwnProperty.call(bookOptions[field], input?.[field]) ? input[field] : fallback
  return {
    view: setting('view', 'both'),
    rows: Number(setting('rows', 7)),
    measure: setting('measure', 'quantity'),
    step: localDepthSteps.includes(input?.step) ? input.step : 'raw',
    quickSide: input?.quickSide === true
  }
}
export function ladderRows(book, side, settings) {
  const rows = book?.[side]?.slice(0, settings.rows) || []
  if (!rows.length) return []
  const peak = new Amount(rows[rows.length - 1].size)
  const display = rows.map((r) => ({
    ...r,
    display: compactBookNumber(r[settings.measure]),
    bar: new Amount(r.size).div(peak).times(100).toDecimalPlaces(2).toNumber()
  }))
  return side === 'asks' ? display.reverse() : display
}
// Keep the exact number in the level details and mark any rounding in the ladder.
export function compactBookNumber(value) {
  if (value.length <= 8) return value
  const n = new Amount(value)
  for (const [unit, name] of [
    ['1e12', 'T'],
    ['1e9', 'B'],
    ['1e6', 'M'],
    ['1e3', 'K']
  ]) {
    if (n.gte(unit)) {
      const scaled = n.div(unit),
        rounded = scaled.toSignificantDigits(4)
      return (scaled.eq(rounded) ? '' : '≈') + rounded.toFixed() + name
    }
  }
  const rounded = n.toSignificantDigits(4)
  const digits = rounded.lt('0.0001') ? rounded.toExponential() : rounded.toFixed()
  return (n.eq(rounded) ? '' : '≈') + digits
}
export function bookAverage(row) {
  return new Amount(row.amount).div(row.size).toSignificantDigits(12).toFixed()
}
