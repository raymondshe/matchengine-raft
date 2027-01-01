import { venueSymbols } from './venueMarkets.js'

export const marketSources = [
  ['venue-spot', '本站现货'], ['venue-perp', '本站永续'], ['spot', '币安现货']
]
export const isVenueTicker = source => source === 'venue-spot' || source === 'venue-perp'
export const marketName = source => marketSources.find(([id]) => id === source)?.[1] || ''
export const venuePairs = source => (venueSymbols[source === 'venue-perp' ? 'perp' : 'spot']).map(s => s+'USDT')
const numberText = s => typeof s === 'string' && s.length <= 48 && /^-?\d{1,40}(?:\.\d{1,16})?$/.test(s) && Number.isFinite(Number(s))
const unsigned = s => numberText(s) && !s.startsWith('-')
const countText = s => typeof s === 'string' && /^(?:0|[1-9]\d{0,38})$/.test(s)
const stamp = t => Number.isSafeInteger(t) && t > 0

export function emptyVenueTicker(symbol, source) {
  return { source, symbol, base:symbol.slice(0,-4), quote:'USDT', price:null, change:null, high:null,
    low:null, volume:null, baseVolume:null, count:null, at:0, spark:[], lastTrade:null }
}
export function readTickerBatch(raw, source, symbols) {
  if ((source !== 'spot' && !isVenueTicker(source)) || raw?.source !== source || !stamp(raw.checkedAt) || !stamp(raw.serverTime) ||
      raw.checkedAt > raw.serverTime || !Array.isArray(raw.rows) || !Array.isArray(raw.missing))
    throw Error('行情来源或时间无效')
  const local = isVenueTicker(source), wanted = new Set(symbols), rows = {}, seen = new Set()
  for (const item of raw.rows) {
    if (!item || !wanted.has(item.symbol) || seen.has(item.symbol) || !stamp(item.openTime) ||
        !stamp(item.closeTime) || item.openTime > item.closeTime || item.closeTime > raw.serverTime+5000 ||
        !unsigned(item.volume) || !unsigned(item.quoteVolume) || !countText(item.count)) throw Error('行情窗口无效')
    const traded = item.count !== '0'
    if (item.lastPrice !== null && !(unsigned(item.lastPrice) && Number(item.lastPrice)>0)) throw Error('最新价无效')
    for (const n of ['openPrice','highPrice','lowPrice'])
      if (traded ? !(unsigned(item[n]) && Number(item[n])>0) : item[n]!==null) throw Error('成交区间价格无效')
    if (traded ? !numberText(item.priceChangePercent) || item.lastPrice===null :
        item.priceChangePercent!==null || Number(item.volume)!==0 || Number(item.quoteVolume)!==0) throw Error('成交统计无效')
    if (traded && (Number(item.lowPrice)>Number(item.highPrice) || [item.openPrice,item.lastPrice].some(p=>
      Number(p)<Number(item.lowPrice) || Number(p)>Number(item.highPrice)))) throw Error('成交价格超出区间')
    const trade=item.lastTrade
    if (local && (item.closeTime!==raw.checkedAt || item.closeTime-item.openTime!==86400000 ||
        ((item.lastPrice!==null)!==!!trade) || (trade && (!countText(trade.seq) || trade.seq==='0' || trade.seq.length>19 || (trade.seq.length===19 && trade.seq>'9223372036854775807') || !stamp(trade.atMs) ||
        trade.atMs>raw.checkedAt || !['ms','s'].includes(trade.precision) || (trade.precision==='s' && trade.atMs%1000!==0) ||
        (trade.atMs>=item.openTime)!==traded)) || !Array.isArray(item.spark) || item.spark.length<42 ||
        item.spark.length>43 || !item.spark.every(p=>p===null || unsigned(p) && Number(p)>0))) throw Error('站内成交时间或走势无效')
    const value=n=>item[n]===null?null:Number(item[n])
    rows[item.symbol] = { source, symbol:item.symbol, ...(local?{base:item.symbol.slice(0,-4),quote:'USDT'}:{}),
      price:value('lastPrice'),priceText:item.lastPrice,open:value('openPrice'),high:value('highPrice'),low:value('lowPrice'),change:value('priceChangePercent'),
      volume:Number(item.quoteVolume),baseVolume:Number(item.volume),volumeText:item.quoteVolume,baseVolumeText:item.volume,
      count:item.count, windowStart:item.openTime, windowEnd:item.closeTime, at:local?(trade?.atMs||0):item.closeTime,
      ...(local?{lastTrade:trade||null,spark:item.spark.map(p=>p===null?null:Number(p))}:{}) }
    seen.add(item.symbol)
  }
  for(const s of raw.missing){
    if(!wanted.has(s) || seen.has(s) || local)throw Error('行情缺失清单无效')
    seen.add(s)
  }
  if(seen.size!==wanted.size)throw Error('行情响应缺少交易对')
  return { rows, checkedAt:raw.checkedAt, serverTime:raw.serverTime, missing:raw.missing }
}
export function publicQuoteStatus(at, serverTime) {
  return stamp(at) && stamp(serverTime) && at <= serverTime+5000 && serverTime-at<=120000 ? 'live' : 'snapshot'
}
export function rankedMarkets(list, key) {
  const field = {涨幅榜:'change',跌幅榜:'change',成交额:'volume','价格↓':'price','价格↑':'price'}[key]
  if(!field)return list
  const asc = key==='跌幅榜' || key==='价格↑'
  return list.slice().sort((a,b)=>{
    if(a[field]==null || b[field]==null)return Number(a[field]==null)-Number(b[field]==null)
    return asc ? a[field]-b[field] : b[field]-a[field]
  })
}

export function readPublicTape(raw, symbol) {
  if (raw?.source !== 'spot' || raw.symbol !== symbol || !stamp(raw.checkedAt) ||
      !Array.isArray(raw.rows) || raw.rows.length > 22) throw Error('成交来源无效')
  let previous
  for (const row of raw.rows) {
    if (!Array.isArray(row) || row.length !== 5 || !stamp(row[0]) || row[0] > raw.checkedAt+5000 ||
        !unsigned(row[1]) || Number(row[1])<=0 || !unsigned(row[2]) || Number(row[2])<=0 ||
        typeof row[3] !== 'boolean' || !countText(row[4]) || (previous && (row[0]>previous[0] ||
          row[4].length>previous[4].length || (row[4].length===previous[4].length && row[4]>=previous[4]))))
      throw Error('逐笔成交顺序或数值无效')
    previous = row
  }
  return { rows: raw.rows, checkedAt: raw.checkedAt }
}
