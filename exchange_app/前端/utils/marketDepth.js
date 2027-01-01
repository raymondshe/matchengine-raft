import Decimal from 'decimal.js'

const Amount = Decimal.clone({ precision: 96 })
const zero = new Amount(0)
const valid = (v) => typeof v === 'string' && /^\d{1,24}(?:\.\d{1,16})?$/.test(v) && new Amount(v).gt(0)
export const localDepthSteps = ['0.05', '0.1', '0.5', '1', '5', '10', '50', '100']
export const depthSources = {
  spot: '公开现货',
  perp: '公开永续',
  'venue-spot': '本站现货',
  'venue-perp': '本站永续'
}
export const depthSource = (feed, venue) =>
  ['venue-mark','venue-margin-mark','venue-index'].includes(feed) ? 'venue-' + venue : feed === 'mark' || feed === 'mark-archive' ? 'perp' : feed

export function compareRevision(a, b) {
  return a.length - b.length || (a === b ? 0 : a < b ? -1 : 1)
}
export function depthMessage(msg, topic, previous) {
  if (
    msg.source !== topic.source ||
    msg.symbol !== topic.symbol ||
    msg.step !== topic.step ||
    (msg.step !== undefined &&
      (!localDepthSteps.includes(msg.step) || !msg.source.startsWith('venue-'))) ||
    typeof msg.revision !== 'string' ||
    !/^(?:0|[1-9]\d{0,19})$/.test(msg.revision)
  )
    throw Error('盘口与所选市场不一致')
  if (msg.event === 'heartbeat') {
    if (msg.revision !== previous) throw Error('盘口序号不同步')
  } else if (msg.event !== 'snapshot') throw Error('盘口消息无效')
  else if (previous !== null && compareRevision(msg.revision, previous) < 0) throw Error('盘口序号倒退')
  return msg.source.startsWith('venue-') ? 'ledger' : 'upstream-http'
}
function levels(rows, bid, step, bands) {
  if (!Array.isArray(rows) || rows.length > 100) throw Error('盘口档数无效')
  if (step && (!Array.isArray(bands) || bands.length !== rows.length)) throw Error('盘口分档不完整')
  let prior,
    size = zero,
    amount = zero
  return rows.map((row, i) => {
    if (
      !Array.isArray(row) ||
      row.length !== 2 ||
      !(valid(row[0]) || (step && bid && row[0] === '0')) ||
      !(
        valid(row[1]) ||
        (step && typeof row[1] === 'string' && /^[1-9]\d{24,35}(?:\.\d{1,8})?$/.test(row[1]))
      )
    )
      throw Error('盘口数据无效')
    const price = new Amount(row[0]),
      qty = new Amount(row[1])
    if (prior && (bid ? prior.lte(price) : prior.gte(price))) throw Error('盘口价格顺序无效')
    prior = price
    size = size.plus(qty)
    let value = price.times(qty),
      details
    if (step) {
      const band = bands[i]
      if (
        !band ||
        !valid(band.first) ||
        !valid(band.last) ||
        !Number.isSafeInteger(band.count) ||
        band.count < 1 ||
        typeof band.quote !== 'string' ||
        !/^\d{1,52}(?:\.\d{1,16})?$/.test(band.quote)
      )
        throw Error('盘口实际档位无效')
      const first = new Amount(band.first),
        last = new Amount(band.last)
      const boundary = (v) => (bid ? v.div(step).floor() : v.div(step).ceil()).times(step)
      value = new Amount(band.quote)
      const low = Amount.min(first, last).times(qty),
        high = Amount.max(first, last).times(qty)
      const correctAmount = band.count === 1 ? value.eq(low) : value.gt(low) && value.lt(high)
      if (
        !boundary(first).eq(price) ||
        !boundary(last).eq(price) ||
        (bid ? first.lt(last) : first.gt(last)) ||
        first.eq(last) !== (band.count === 1) ||
        !correctAmount
      )
        throw Error('盘口分档金额或价格无效')
      details = { first: band.first, last: band.last, count: band.count }
    }
    amount = amount.plus(value)
    return {
      ...details,
      price: price.toFixed(),
      quantity: qty.toFixed(),
      size: size.toFixed(),
      amount: amount.toFixed()
    }
  })
}
export function readDepth(msg, topic) {
  depthMessage(msg, topic, null)
  if (
    msg.event !== 'snapshot' ||
    !Number.isSafeInteger(msg.checkedAt) ||
    msg.checkedAt < 1 ||
    (msg.asOf !== null && (!Number.isSafeInteger(msg.asOf) || msg.asOf < 1)) ||
    typeof msg.bidLimitReached !== 'boolean' ||
    typeof msg.askLimitReached !== 'boolean'
  )
    throw Error('盘口快照无效')
  const bids = levels(msg.bids, true, msg.step, msg.bands?.bids),
    asks = levels(msg.asks, false, msg.step, msg.bands?.asks)
  const bid = bids[0]?.first ?? bids[0]?.price,
    ask = asks[0]?.first ?? asks[0]?.price
  const mid = bid && ask ? new Amount(bid).plus(ask).div(2).toFixed() : bid || ask || null
  const spread = bid && ask ? new Amount(ask).minus(bid).toFixed() : null
  return { ...msg, bids, asks, mid, spread }
}
const last = (rows) => rows[rows.length - 1]
export function depthSteps(book) {
  if (!book?.mid) return []
  const prices = [book.asks[0], last(book.asks), book.bids[0], last(book.bids)]
    .filter(Boolean)
    .map((r) => r.price)
  const width = Amount.max(...prices).minus(Amount.min(...prices))
  const typical = width.isZero() ? new Amount(book.mid).div(10000) : width.div(40)
  const unit = new Amount(10).pow(Math.max(-16, typical.e))
  return [1, 5, 10, 50]
    .map((m) => unit.times(m))
    .filter((step) => step.lt(book.mid))
    .map((step) => step.toFixed())
}

export function groupDepth(book, interval) {
  if (!book || interval === 'raw' || book.step === interval) return book
  if (book.step) throw Error('请选择与盘口一致的价格档距')
  if (!valid(interval)) throw Error('无效的价格档距')
  const step = new Amount(interval)
  function group(rows, bid) {
    const result = []
    for (const row of rows) {
      const ticks = new Amount(row.price).div(step)
      const price = (bid ? ticks.floor() : ticks.ceil()).times(step).toFixed()
      let band = last(result)
      if (!band || band.price !== price) {
        band = { price, first: row.price, quantity: '0', count: 0 }
        result.push(band)
      }
      band.count++
      band.last = row.price
      band.quantity = new Amount(band.quantity).plus(row.quantity).toFixed()
      band.size = row.size
      band.amount = row.amount
    }
    return result
  }
  return { ...book, step: interval, bids: group(book.bids, true), asks: group(book.asks, false) }
}

export function depthPlot(book, span, byQuote) {
  if (!book?.mid) return null
  const mid = new Amount(book.mid),
    measure = byQuote ? 'amount' : 'size'
  const edges = [
    ...book.bids.slice(-1),
    ...book.asks.slice(-1),
    ...book.bids.slice(0, 1),
    ...book.asks.slice(0, 1)
  ]
  let half =
    span === 'all' ? Amount.max(...edges.map((r) => mid.minus(r.price).abs())) : mid.times(span).div(100)
  if (half.isZero()) half = mid.times('0.005')
  const lo = Amount.max(0, mid.minus(half)),
    hi = mid.plus(half),
    width = hi.minus(lo)
  const x = (p) => new Amount(p).minus(lo).div(width).toNumber()
  const sides = ['bids', 'asks'].map((side) =>
    book[side].filter((r) => new Amount(r.price).gte(lo) && new Amount(r.price).lte(hi))
  )
  // A crossed local book can have levels better than the near edge of the viewport.
  // Include that already accumulated size at the edge, even if no level falls inside it.
  const paths = sides.map((rows, i) => {
    const bid = i === 0,
      all = book[bid ? 'bids' : 'asks']
    const before = all.filter((r) => (bid ? new Amount(r.price).gt(hi) : new Amount(r.price).lt(lo)))
    const start = last(before)
    const path = rows.map((r) => ({
      x: x(r.price),
      total: r[measure],
      price: r.price,
      side: bid ? 'bids' : 'asks'
    }))
    if (start) path.unshift({ x: bid ? 1 : 0, total: start[measure] })
    const capped = bid ? book.bidLimitReached : book.askLimitReached
    const end = last(path)
    if (
      end &&
      (!capped || (bid ? new Amount(last(all).price).lt(lo) : new Amount(last(all).price).gt(hi)))
    ) {
      path.push({ x: bid ? 0 : 1, total: end.total })
    }
    return path
  })
  const max = Amount.max(0, ...paths.flat().map((p) => new Amount(p.total)))
  return {
    min: lo.toFixed(),
    center: lo.plus(hi).div(2).toFixed(),
    max: hi.toFixed(),
    ceiling: max.toFixed(),
    bids: paths[0].map((p) => ({ ...p, y: max.isZero() ? 0 : new Amount(p.total).div(max).toNumber() })),
    asks: paths[1].map((p) => ({ ...p, y: max.isZero() ? 0 : new Amount(p.total).div(max).toNumber() }))
  }
}

export function sweep(book, direction, input) {
  if (book?.step || !valid(input) || !['buy', 'sell'].includes(direction)) return null
  const buy = direction === 'buy',
    rows = book?.[buy ? 'asks' : 'bids']
  if (!rows) return null
  const target = new Amount(input)
  let remaining = target,
    cash = zero,
    worst = null
  for (const row of rows) {
    const filled = Amount.min(row.quantity, remaining)
    cash = cash.plus(filled.times(row.price))
    remaining = remaining.minus(filled)
    worst = row.price
    if (remaining.isZero()) break
  }
  const quantity = target.minus(remaining),
    average = quantity.isZero() ? null : cash.div(quantity)
  const slip = average ? average.minus(rows[0].price).abs().div(rows[0].price).times(100) : null
  return {
    quantity: quantity.toFixed(),
    amount: cash.toFixed(),
    remaining: remaining.toFixed(),
    worst,
    average: average?.toSignificantDigits(16).toFixed() ?? null,
    slippage: slip?.toFixed(4) ?? null,
    truncated: !remaining.isZero() && (buy ? book.askLimitReached : book.bidLimitReached)
  }
}
