import Decimal from 'decimal.js'
import {validSpotPeg} from './spotPeg.js'
import {validOrderFill} from './tradeActivity.js'
import { bucketStart } from './chart.js'

export const priceMatchLevels = [1, 5, 10, 20]
export function priceMatchMode(group, level) {
  return ['OPPONENT','QUEUE'].includes(group) && priceMatchLevels.includes(level)
    ? group + (level === 1 ? '' : '_' + level) : ''
}
export function priceMatchTerms(mode) {
  if (typeof mode !== 'string') return null
  const [group, rank] = mode.split('_')
  const level = rank === undefined ? 1 : Number(rank)
  return mode && priceMatchMode(group,level) === mode ? { group, level } : null
}
export function priceMatchLabel(mode) {
  const terms = priceMatchTerms(mode)
  return terms ? (terms.group === 'QUEUE' ? '排队价' : '对手价') + ' · 第 ' + terms.level + ' 档' : ''
}
export function priceMatchSide(mode, side) {
  const terms = priceMatchTerms(mode)
  if (!terms || !['buy','sell'].includes(side)) return null
  return terms.group === 'QUEUE' ? side : side === 'buy' ? 'sell' : 'buy'
}
export function validPricing(q, symbol, side, mode) {
  const terms = priceMatchTerms(mode)
  if (!q || !terms || !['buy','sell'].includes(side) || q.source !== 'venue-perp' ||
      q.symbol !== symbol || q.side !== side || q.priceMatch !== mode ||
      q.bookSide !== priceMatchSide(mode,side) || q.level !== terms.level ||
      !Number.isSafeInteger(q.atMs) || q.atMs < 1230768000000 ||
      typeof q.bookRevision !== 'string' || !/^[1-9]\d{0,18}$/.test(q.bookRevision) ||
      !Array.isArray(q.levels) || q.levels.length !== q.level || q.price !== q.levels[q.level-1]) return false
  return q.levels.every((p,i) => typeof p === 'string' && /^(?:0|[1-9]\d{0,9})(?:\.\d{1,2})?$/.test(p) &&
    new Decimal(p).gt(0) && new Decimal(p).lte('1000000000') &&
    (i === 0 || (q.bookSide === 'buy' ? new Decimal(p).lt(q.levels[i-1]) : new Decimal(p).gt(q.levels[i-1]))))
}
export async function previewPricing(request,symbol,side,mode) {
  if (!priceMatchSide(mode,side)) throw Error('请选择盘口方向和档位')
  const q = await request('/market/price-match?symbol='+encodeURIComponent(symbol)+'&side='+side+'&priceMatch='+mode)
  if (!validPricing(q,symbol,side,mode)) throw Error('盘口回报与所选档位不一致，请重新核对')
  return q
}
export function pricingReference(q, symbol, side, rank=q?.level, lastFill) {
  if (q?.source==='venue-spot' ? !validSpotPeg(q,symbol,side) : !validPricing(q,symbol,side,q?.priceMatch)) return null
  if (!Number.isInteger(rank) || rank<1 || rank>q.level) return null
  const label=rank===q.level?'盘口委托价':(q.bookSide==='buy'?'买盘':'卖盘')+'第 '+rank+' 档'
  const end=q.source==='venue-spot' && validOrderFill(lastFill) && lastFill.atMs>=q.atMs ? {windowEnd:lastFill.atMs} : {}
  return { ...end, source:q.source, symbol:symbol+'USDT', interval:'1m', field:'cursor',
    price:q.levels[rank-1], eventKind:'pricing', eventTime:q.atMs, openTime:bucketStart(q.atMs,'1m'), label }
}
