import Decimal from 'decimal.js'

const modes = ['PRIMARY_PEG', 'MARKET_PEG']
export function spotPegTerms(mode, rank) {
  if (!modes.includes(mode) || !/^[1-9]\d{0,2}$/.test(String(rank)) || Number(rank)>101) {
    throw Error('请选择第 1 至 101 档的现货盘口价格')
  }
  return {pegPriceType:mode, pegOffsetType:'PRICE_LEVEL', pegOffsetValue:Number(rank)-1}
}
export const spotPegSide = (mode, side) => mode === 'PRIMARY_PEG' ? side : side === 'buy' ? 'sell' : 'buy'
export const spotPegLabel = q => (q.pegPriceType === 'PRIMARY_PEG' ? '排队价' : '对手价') + ' · 第 ' + ((q.pegOffsetValue ?? 0) + 1) + ' 档'
export function pegPolicyAllowed(mode, policy) {
  return mode === 'PRIMARY_PEG' ? ['GTC','GTD','POST_ONLY'].includes(policy) : mode === 'MARKET_PEG' && ['GTC','GTD','IOC','FOK'].includes(policy)
}
const tick = s => typeof s==='string' && /^(?:0|[1-9]\d{0,9})(?:\.\d{1,2})?$/.test(s) && new Decimal(s).gt(0) && new Decimal(s).lte(1000000000)
export function validSpotPeg(q, symbol, side, terms=q) {
  if (!q || !terms || !modes.includes(terms.pegPriceType) || q.pegPriceType!==terms.pegPriceType ||
      q.pegOffsetValue!==(terms.pegOffsetValue ?? 0) || !Number.isInteger(q.pegOffsetValue) ||
      q.pegOffsetValue<0 || q.pegOffsetValue>100 || q.pegOffsetType!=='PRICE_LEVEL' ||
      q.source!=='venue-spot' || q.symbol!==symbol || !['buy','sell'].includes(side) || q.side!==side ||
      q.bookSide!==spotPegSide(q.pegPriceType,side) || q.level!==q.pegOffsetValue+1 ||
      !Number.isSafeInteger(q.atMs) || q.atMs<1230768000000 || typeof q.bookRevision!=='string' ||
      !/^[1-9]\d{0,18}$/.test(q.bookRevision) || (q.bookRevision.length===19 && q.bookRevision>'9223372036854775807') ||
      !Array.isArray(q.levels) || q.levels.length!==q.level || q.peggedPrice!==q.levels[q.level-1] ||
      (q.submittedPrice!==undefined && !tick(q.submittedPrice))) return false
  return q.levels.every((p,i) => tick(p) && (!i || (q.bookSide==='buy' ? new Decimal(p).lt(q.levels[i-1]) : new Decimal(p).gt(q.levels[i-1]))))
}
export async function previewSpotPeg(request,symbol,side,terms,order) {
  const path='/market/spot-peg?symbol='+encodeURIComponent(symbol)+'&side='+encodeURIComponent(side)+
    '&pegPriceType='+terms.pegPriceType+'&pegOffsetType=PRICE_LEVEL&pegOffsetValue='+terms.pegOffsetValue+
    (order?'&order='+encodeURIComponent(order):'')
  const q=await request(path)
  if (!validSpotPeg(q,symbol,side,terms) || q.submittedPrice!==undefined) throw Error('现货盘口回报与所选档位不一致')
  return q
}
export const pricingPrice=q=>q?.peggedPrice ?? q?.price

export function samePegTerms(accepted, requested) {
  if (!requested?.pegPriceType) return accepted?.pegPriceType===undefined
  return accepted?.pegPriceType===requested.pegPriceType && accepted.pegOffsetType==='PRICE_LEVEL' &&
    accepted.pegOffsetValue===(requested.pegOffsetValue ?? 0) && (accepted.price ?? null)===(requested.price ?? null)
}
export const hasPegLeg = condition => !!(condition?.takeProfit?.pegPriceType || condition?.stopLoss?.pegPriceType)

// The sample cites the triggering print, or the enrollment reference for an immediate maker.
export function conditionSample(row) {
  const sample = row?.executionPricing
  const leg = row?.[sample?.leg]
  if (!leg?.pegPriceType || !['takeProfit','stopLoss'].includes(sample.leg)) return null
  const maker = leg.execution === 'maker'
  const fill = maker ? row.referenceSeq : row.observedSeq
  const time = maker ? row.referenceAt : row.observedAt
  if ((!maker && row.winner !== sample.leg) || typeof fill !== 'string' || !/^[1-9]\d*$/.test(fill) ||
      sample.fill !== fill || !Number.isSafeInteger(time) || time < 1230768000000 ||
      !Number.isSafeInteger(sample.atMs) || sample.atMs < time) return null
  if (sample.quote === null) return typeof sample.reason === 'string' && sample.reason.length > 0 ? sample : null
  return sample.reason === '' && validSpotPeg(sample.quote,row.symbol,row.side,leg) &&
    sample.quote.atMs === sample.atMs && (sample.quote.submittedPrice ?? null) === (leg.price ?? null) ? sample : null
}
