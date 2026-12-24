import Decimal from 'decimal.js'

const Money = Decimal.clone({precision: 40})
export function marginPoints(raw) {
  if (!/^(?:\d{1,4}(?:\.\d{1,2})?|\.\d{1,2})$/.test(String(raw))) throw Error('浮动比例最多两位小数')
  const points = new Money(raw).times(100).toNumber()
  if (points < 1 || points > 100000) throw Error('浮动比例须在 0.01% 至 1000% 之间')
  return points
}
export function publicFloat(value, expectedPrice, atMs) {
  if (!value || !Number.isInteger(value.basisPoints) || value.basisPoints < 1 || value.basisPoints > 100000 ||
      !Number.isSafeInteger(value.asOf) || value.asOf < 1 || !['coingecko','configured'].includes(value.source) ||
      typeof value.rate !== 'string' || !/^\d{1,6}(\.\d{1,8})?$/.test(value.rate)) throw Error('浮动参考价资料无效')
  const rate = new Money(value.rate)
  if (!rate.gt(0) || rate.gt(100000)) throw Error('浮动参考价超出范围')
  const price = rate.times(value.basisPoints).div(10000).toDecimalPlaces(2, Decimal.ROUND_HALF_UP)
  if (!price.gt(0) || (expectedPrice !== undefined && !price.eq(expectedPrice))) throw Error('浮动比例与成交单价不一致')
  if (atMs !== undefined && (!Number.isSafeInteger(atMs) || atMs < value.asOf*1000 || atMs >= (value.asOf+180)*1000))
    throw Error('参考行情已过期，请重新获取')
  const {basisPoints,asOf,source,rate:original}=value
  return {basisPoints,asOf,rate:original,source}
}
export function floatingDraft(percent, reference) {
  if (!reference) throw Error('请先读取有效的 USDT/CNY 参考价')
  const q=publicFloat({...reference,basisPoints:marginPoints(percent)})
  return {price:new Money(q.rate).times(q.basisPoints).div(10000).toFixed(2,Decimal.ROUND_HALF_UP),
    pricing:{type:'floating',basisPoints:q.basisPoints,asOf:q.asOf}}
}
export function sameFloat(a,b) {
  if (!a || !b) return !a && !b
  return ['basisPoints','asOf','rate','source'].every(k=>a[k]===b[k])
}
export function floatLabel(q) {
  return '浮动 '+new Money(q.basisPoints).div(100).toFixed(2)+'% · 参考价 ¥'+q.rate
}
export function sourceLabel(source) {return source==='coingecko'?'CoinGecko':'配置的行情源'}
