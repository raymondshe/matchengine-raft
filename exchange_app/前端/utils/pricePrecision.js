export function chartPrecision(close, unit) {
  if (unit === 'BTC') return 8
  if (!close) return 2
  return Math.min(8, Math.max(2, 3 - Math.floor(Math.log10(close))))
}

// Use the decimals present in exchange data, including numbers formatted with an exponent.
export function decimalPlaces(value) {
  if (!Number.isFinite(value) || value === 0) return 0
  const [mantissa, exponent = '0'] = String(value).split(/e/i)
  return Math.min(16, Math.max(0, (mantissa.split('.')[1]?.length || 0) - Number(exponent)))
}
export function candlePriceDigits(row, unit, source) {
  const minimum = source === 'venue-spot' || source === 'venue-perp' ? 2 : chartPrecision(row?.[4], unit)
  return row ? Math.max(minimum, ...row.slice(1, 5).map(decimalPlaces)) : minimum
}

export function num(value, digits = 2, min = digits) {
  if (!Number.isFinite(Number(value))) return '—'
  const number = Number(value)
  const fixed = Math.abs(number).toFixed(digits)
  const [integer, decimals = ''] = fixed.split('.')
  let fraction = decimals.replace(/0+$/, '')
  if (fraction.length < min) fraction = decimals.slice(0, min)
  const sign = number < 0 && Number(fixed) !== 0 ? '-' : ''
  return sign + integer.replace(/\B(?=(\d{3})+(?!\d))/g, ',') + (fraction ? '.' + fraction : '')
}
