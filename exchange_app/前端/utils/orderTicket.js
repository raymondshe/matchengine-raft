import { pegPolicyAllowed, spotPegTerms, validSpotPeg } from './spotPeg.js'
import {validQuoteReceipt} from './quoteMarket.js'
import { checkPrevention,matchesOrderQuantity } from './selfTrade.js'
import { priceMatchTerms, validPricing } from './priceMatch.js'
import { quantityStep, venueSymbols } from './venueMarkets.js'
import { validOrderFill } from './tradeActivity.js'
import Decimal from 'decimal.js'
import {validIceberg} from './iceberg.js'
import { marginEffects, canBorrow } from './marginCredit.js'
import { bucketStart, chartDate, chartClockLabel, periodName, zoneName } from './chart.js'
import { anchorCount, drawingLabel } from './chartDrawings.js'

const Amount = Decimal.clone({ precision: 80 })
const owns = (table, key) => Object.prototype.hasOwnProperty.call(table, key)
const fixed = (v) => typeof v === 'string' && /^(?:\d{1,20}(?:\.\d{1,8})?|\.\d{1,8})$/.test(v)
export const orderPolicies = {
  GTC: ['持续有效 GTC', '未成交部分继续挂单，直至成交或撤销。'],
  IOC: ['即时成交 IOC', '立即按限价撮合，未成交余量到期释放。'],
  FOK: ['全部成交 FOK', '必须立即全部成交，数量不足时整笔到期。'],
  POST_ONLY: ['只挂单 Post Only', '只进入订单簿，将立即成交的委托会被拒绝。'],
  GTD: ['指定时间到期 GTD', '到期自动撤回未成交余量，已成交部分保留。']
}
export const deadlineLabel = (ms) => chartDate(ms, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss') + ' 北京时间'
export function normalizeDeadline(ms, now) {
  if (!Number.isSafeInteger(ms) || ms < 1000 || ms >= 253402300799000) throw Error('请输入有效的到期日期和时间')
  const end = Math.floor(ms / 1000) * 1000
  if (!Number.isFinite(now) || end <= now + 600000) throw Error('到期时间须晚于服务器当前时间十分钟')
  return end
}
export const priceFields = { open: '开盘', high: '最高', low: '最低', close: '收盘', cursor: '图上价位', execution:'实际成交价', drawing:'画线锚点' }
export const chartSources = {
  'venue-spot': '本站现货成交',
  'venue-perp': '本站合约成交',
  'venue-mark': '合约标记价',
  'venue-margin-mark': '逐仓参考价',
  'venue-index': '永续指数价',
  spot: '币安公开现货',
  mark: '币安合约标记价',
  'mark-archive': '币安标记价归档'
}
export function priceAtTick(value) {
  if (
    !['number', 'string'].includes(typeof value) ||
    String(value).trim() === '' ||
    !Number.isFinite(Number(value))
  )
    return ''
  const p = new Amount(value).toDecimalPlaces(2, Decimal.ROUND_HALF_UP)
  return p.gt(0) && p.lte(1000000000) ? p.toFixed() : ''
}
export function candlePrices(row) {
  if (!Array.isArray(row) || !Number.isSafeInteger(row[0])) return []
  return ['open', 'high', 'low', 'close']
    .map((field, i) => ({ field, price: priceAtTick(row[i + 1]) }))
    .filter((v) => v.price)
}
export function executionOrigin(last,symbol,source,interval) {
  if (!last || !['venue-spot','venue-perp'].includes(source) || !owns(periodName,interval) ||
      !Number.isSafeInteger(last.atMs) || typeof symbol!=='string' || !symbol.endsWith('USDT')) return null
  const origin={source,symbol,interval,openTime:bucketStart(last.atMs,interval),field:'execution',price:last.price,
    execution:{seq:last.seq,atMs:last.atMs,precision:last.precision}}
  return validOrigin(origin,symbol.slice(0,-4))?origin:null
}
export function priceOriginLabel(o, zone = 'Asia/Shanghai') {
  if (o.field === 'drawing' && o.drawing) {
    return chartSources[o.source]+' · '+periodName[o.interval]+' · '+chartClockLabel(o.drawing.atMs,zone,'YYYY-MM-DD HH:mm:ss')+
      ' '+zoneName(zone)+' · '+drawingLabel(o.drawing.tool)+' 锚点 '+'ABC'[o.drawing.point]
  }
  if(o.execution){
    const e=o.execution
    const when=chartClockLabel(e.atMs,zone,e.precision==='ms'?'YYYY-MM-DD HH:mm:ss.SSS':'YYYY-MM-DD HH:mm:ss')
    return chartSources[o.source]+' · '+periodName[o.interval]+' · '+when+' '+zoneName(zone)+' · 来源成交 #'+e.seq
  }
  return (
    chartSources[o.source] +
    ' · ' +
    periodName[o.interval] +
    ' · ' +
    chartClockLabel(o.openTime, zone, 'YYYY-MM-DD HH:mm:ss') +
    ' ' +
    zoneName(zone) +
    ' · ' +
    priceFields[o.field]
  )
}
export function referenceForFrame(quote, source, interval) {
  if (!quote || quote.source !== source) return null
  const timestamped = quote.eventKind === 'drawing' || ['venue-spot', 'venue-perp'].includes(source) ||
    (['venue-mark','venue-margin-mark'].includes(source) && ['position-exit','margin-call'].includes(quote.eventKind))
  if (timestamped && Number.isSafeInteger(quote.eventTime) && owns(periodName,interval)) {
    return { ...quote, interval, openTime: bucketStart(quote.eventTime,interval) }
  }
  return quote.interval === interval ? quote : null
}
export function fillReference(fill, symbol, venue) {
  if (!validOrderFill(fill) || !['spot', 'perp'].includes(venue) ||
      !venueSymbols[venue].some((base) => symbol === base + 'USDT') ||
      fill.atMs < 1230768000000) return null
  const start = fill.orderTime
  return {
    source: 'venue-' + venue, symbol, interval: '1m', eventTime: fill.atMs,
    openTime: bucketStart(fill.atMs, '1m'), price: fill.price, label: '实际成交价',
    windowStart: Number.isSafeInteger(start) && start >= 1230768000000 && start <= fill.atMs ? start : null,
    windowLabel: '下单至成交'
  }
}
export function expiryRelease(order) {
  if (!order?.expiry) return ''
  if (order.intent==='close') return '已释放可平数量'
  const e=order.expiry
  const coin=order.venue==='spot' && order.side==='sell' ? (order.symbol || order.asset) : 'USDT'
  return '解冻 '+e.released+' '+coin+(e.repaid && e.repaid!=='0' ? ' · 其中自动还款 '+e.repaid+' '+coin : '')
}
export function expiryReference(order) {
  if (!validOrderRecord(order) || order.timeInForce !== 'GTD' || !order.expiry) return null
  return {
    source: 'venue-'+order.venue, symbol: order.symbol + 'USDT', interval: '1m', field: 'cursor',
    eventKind: 'expiry', eventTime: order.goodTillDate, openTime: bucketStart(order.goodTillDate, '1m'),
    price: order.price, label: '到期限价', windowStart: order.created * 1000, windowLabel: '下单至到期'
  }
}
export function validOrigin(o, symbol) {
  return (
    !!o &&
    o.symbol === symbol + 'USDT' &&
    owns(chartSources, o.source) &&
    owns(periodName, o.interval) &&
    owns(priceFields, o.field) &&
    Number.isSafeInteger(o.openTime) &&
    o.openTime >= 1230739200000 &&
    o.openTime % 1000 === 0 &&
    fixed(o.price) &&
    new Amount(o.price).gt(0) &&
    new Amount(o.price).lte(1000000000) &&
    new Amount(o.price).mod('.01').isZero() &&
    (o.drawing === undefined ? o.field !== 'drawing' : (o.field === 'drawing' && !!o.drawing &&
      Object.keys(o.drawing).length === 3 && Number.isInteger(o.drawing.point) && o.drawing.point>=0 &&
      o.drawing.point<anchorCount(o.drawing.tool) && Number.isSafeInteger(o.drawing.atMs) &&
      o.drawing.atMs%1000===0 && bucketStart(o.drawing.atMs,o.interval)===o.openTime)) &&
    ((o.execution===undefined && o.field!=='execution') || (!!o.execution && ['venue-spot','venue-perp'].includes(o.source) && o.field==='execution' &&
      typeof o.execution.seq==='string' && /^[1-9]\d{0,18}$/.test(o.execution.seq) &&
      (o.execution.seq.length<19 || o.execution.seq<='9223372036854775807') &&
      Number.isSafeInteger(o.execution.atMs) && bucketStart(o.execution.atMs,o.interval)===o.openTime &&
      ['s','ms'].includes(o.execution.precision) && (o.execution.precision==='ms' || o.execution.atMs%1000===0)))
  )
}
export function orderAmount(raw, step, name) {
  const v = String(raw ?? '').trim()
  if (!fixed(v)) throw Error('请输入有效的' + name)
  const a = new Amount(v)
  if (!a.gt(0) || a.gt(1000000000) || !a.mod(step).isZero())
    throw Error(name + '须为 ' + step + ' 的正整数倍，且不超过 10 亿')
  return a
}
export function makeOrderTicket({
  selfTradePreventionMode,
  symbol,
  venue,
  wallet,
  side,
  type,
  policy,
  goodTillDate,
  serverNow = Date.now(),
  price,
  priceMatch,
  spotPeg,
  quantity,
  quoteOrderQty,
  leverage,
  contract,
  sideEffectType = 'NO_SIDE_EFFECT',
  autoRepayAtCancel = true,
  origin
}) {
  if (
    !['buy', 'sell'].includes(side) ||
    !['market', 'limit'].includes(type) ||
    !['spot', 'perp'].includes(venue) ||
    !owns(orderPolicies, policy)
  )
    throw Error('请重新选择委托方式')
  if (wallet?.startsWith('margin:') && (venue !== 'spot' || wallet !== 'margin:' + symbol || !venueSymbols.margin.includes(symbol)))
    throw Error('逐仓账户与交易对不符')
  const byQuote = quoteOrderQty !== undefined
  if (byQuote && (venue !== 'spot' || type !== 'market' || quantity !== undefined || contract))
    throw Error('按 USDT 金额仅适用于单笔现货或逐仓市价委托')
  const p = orderAmount(price, '0.01', '价格')
  const q = byQuote ? orderAmount(quoteOrderQty, '0.00000001', 'USDT 金额') : orderAmount(quantity, quantityStep(venue,symbol), '数量')
  if (!contract && (byQuote ? q : p.times(q)).lt(5)) throw Error('最小委托金额为 5 USDT')
  const body = {
    kind: 'order',
    venue,
    symbol,
    side,
    type,
    ...(byQuote ? {quoteOrderQty:q.toFixed()} : {quantity:q.toFixed()}),
    leverage,
    wallet: wallet.startsWith('margin:') ? 'margin' : wallet,
    intent: contract ? 'close' : 'open',
    contract: contract || ''
  }
  if (spotPeg) {
    if (venue!=='spot' || type!=='limit' || contract || origin || priceMatch || !pegPolicyAllowed(spotPeg.pegPriceType,policy)) throw Error('此委托不支持所选现货盘口方式')
    Object.assign(body,spotPegTerms(spotPeg.pegPriceType,spotPeg.pegOffsetValue+1),{kind:'spot_peg_order'})
  } else if (priceMatch !== undefined) {
    if (venue !== 'perp' || type !== 'limit' || !priceMatchTerms(priceMatch) || origin) throw Error('盘口取价须选择合约限价和有效档位')
    body.priceMatch = priceMatch
  } else body.price = p.toFixed()
  if (selfTradePreventionMode !== undefined) body.selfTradePreventionMode = checkPrevention(venue,selfTradePreventionMode)
  if (!owns(marginEffects, sideEffectType)) throw Error('请选择有效的借还模式')
  if (sideEffectType !== 'NO_SIDE_EFFECT') {
    if (body.wallet !== 'margin' || venue !== 'spot') throw Error('自动借还只支持逐仓委托')
    body.sideEffectType = sideEffectType
    if (canBorrow(sideEffectType)) {
      if (typeof autoRepayAtCancel !== 'boolean') throw Error('撤单还款选项无效')
      body.autoRepayAtCancel = autoRepayAtCancel
    }
  }
  if (type === 'limit') {
    if (policy === 'POST_ONLY' && venue === 'spot') body.type = 'limit_maker'
    else body.timeInForce = policy === 'POST_ONLY' ? 'GTX' : policy
    if (policy === 'GTD') {
      if (venue === 'spot' && contract) throw Error('现货定时限价不能指定合约仓位')
      body.goodTillDate = normalizeDeadline(goodTillDate, serverNow)
    }
  }
  if (origin?.field==='execution' && (!validOrigin(origin,symbol) || !p.eq(origin.price))) throw Error('来源成交与确认价格不符')
  if (origin?.field==='drawing' && (!validOrigin(origin,symbol) || !p.eq(origin.price))) throw Error('画线锚点与确认价格不符')
  if (origin && validOrigin(origin, symbol) && p.eq(origin.price)) body.chartPrice = { ...origin }
  return body
}
const seq = (v) => typeof v === 'string' && /^(0|[1-9]\d{0,18})$/.test(v)
export function validOrderRecord(r) {
  if (
    !r ||
    typeof r.id !== 'string' ||
    !r.id ||
    !seq(r.seq) ||
    r.seq === '0' ||
    !seq(r.revision) ||
    !['spot', 'perp'].includes(r.venue) ||
    !['buy', 'sell'].includes(r.side) ||
    !['limit', 'market'].includes(r.type) ||
    !['open', 'close'].includes(r.intent) ||
    !['open', 'cancelled', 'filled', 'expired', 'expired_in_match'].includes(r.state) ||
    !owns(orderPolicies, r.timeInForce) ||
    !Number.isSafeInteger(r.created) ||
    typeof r.symbol !== 'string' ||
    !(r.venue === 'perp' ? r.wallet === 'futures' : ['spot', 'margin:' + r.symbol].includes(r.wallet))
  )
    return false
  if (r.iceberg != null && !validIceberg(r))return false
  if (r.quoteOrder != null && (r.venue!=='spot' || r.type!=='market' || !validQuoteReceipt(r.quoteOrder,r.symbol,r.side) ||
      r.quoteOrder.baseFilled!==r.filled || r.quoteOrder.sizedBase!==r.quantity)) return false
  if (![r.price, r.quantity, r.filled, r.remaining, r.reserve].every(fixed)) return false
  if (r.spotPeg!=null && (r.venue!=='spot' || r.type!=='limit' || !seq(r.pegRevision) || !validSpotPeg(r.spotPeg,r.symbol,r.side) || r.spotPeg.peggedPrice!==r.price || !pegPolicyAllowed(r.spotPeg.pegPriceType,r.timeInForce))) return false
  if (r.priceMatch != null && (r.venue!=='perp' || r.type!=='limit' || !priceMatchTerms(r.priceMatch))) return false
  if (r.pricing && (!validPricing(r.pricing,r.symbol,r.side,r.priceMatch) || r.pricing.price!==r.price)) return false
  if (r.initialPricing && (r.venue!=='perp' || !validPricing(r.initialPricing,r.symbol,r.side,r.initialPricing.priceMatch))) return false
  if (r.timeInForce === 'GTD') {
    if ((r.venue === 'spot' && r.intent !== 'open') || r.type !== 'limit' || !Number.isSafeInteger(r.goodTillDate) ||
        r.goodTillDate <= 0 || r.goodTillDate >= 253402300799000 || r.goodTillDate % 1000 !== 0) return false
    if (r.state === 'expired' && (!r.expiry || r.expiry.quantity !== r.remaining ||
        !fixed(r.expiry.released) || !Number.isSafeInteger(r.expiry.atMs) || r.expiry.atMs < r.goodTillDate)) return false
    if (r.state !== 'expired' && r.expiry != null) return false
    if (r.venue === 'spot' && r.expiry) {
      const x = r.expiry
      if (x.asset !== (r.side==='buy' ? 'USDT' : r.symbol) || !fixed(x.repaid) ||
          new Amount(x.repaid).gt(x.released) || !new Amount(x.released).gt(0) ||
          (r.side==='sell' && x.released!==r.remaining) ||
          (x.repaid!=='0' && (r.wallet==='spot' || r.autoRepayAtCancel!==true))) return false
    }
  } else if (r.goodTillDate != null || r.expiry != null) return false
  return (
    new Amount(r.price).gt(0) &&
    new Amount(r.quantity).gt(0) &&
    matchesOrderQuantity(r.filled,r.remaining,r.preventedQuantity ?? '0',r.quantity) &&
    (r.state === 'open' || new Amount(r.reserve).isZero()) &&
    (!r.chartPrice || validOrigin(r.chartPrice, r.symbol))
  )
}
