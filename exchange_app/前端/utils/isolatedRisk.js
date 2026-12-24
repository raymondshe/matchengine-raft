import Decimal from 'decimal.js'
import { venueSymbols } from './venueMarkets.js'

const amount = value => typeof value === 'string' && /^\d+(?:\.\d{1,8})?$/.test(value)
const seq = value => typeof value === 'string' && /^[1-9]\d*$/.test(value)
const id = value => typeof value === 'string' && /^[a-f\d]{8}(?:-[a-f\d]{4}){3}-[a-f\d]{12}$/i.test(value)
export function validPolicy(p) {
  return !!p && p.ruleRevision === '1' && typeof p.enabled === 'boolean' &&
    p.source === 'spot' && p.callPercent === 122 && p.targetPercent === 150 &&
    (seq(p.revision) || (p.revision === '0' && !p.enabled))
}
export function matchesPolicy(r, owner, symbol, body) {
  return r?.owner === owner && r.symbol === symbol && r.wallet === 'margin:' + symbol && validPolicy(r.topUpPolicy) &&
    r.topUpPolicy.enabled === body.enabled && new Decimal(r.topUpPolicy.revision).eq(new Decimal(body.expectedRevision).plus(1))
}
export function boundaryText(boundary) {
  if (!boundary) return '—'
  if (boundary.direction === 'always') return '所有有效标记价均触线'
  if (boundary.direction === 'none') return '无触发价'
  if (!['up','down'].includes(boundary.direction) || !amount(boundary.price)) return '—'
  return (boundary.direction === 'up' ? '≥ ' : '≤ ') + boundary.price + ' USDT'
}
export function validRisk(account, symbol) {
  const r = account?.risk
  if (!venueSymbols.margin.includes(symbol) || account?.symbol !== symbol || account.wallet !== 'margin:' + symbol ||
      !r || r.callPercent !== 122 || r.liquidationPercent !== 110 || r.targetPercent !== 150) return false
  return [r.call,r.liquidation].every(b => !!b && (
    ['always','none'].includes(b.direction) ? b.price === null : ['up','down'].includes(b.direction) && amount(b.price) && new Decimal(b.price).gt(0)))
}
export function riskLifetime(account) {
  const sampled=account?.risk?.asOfMs, mark=account?.markTime
  if (!account?.fresh || !Number.isSafeInteger(sampled) || !Number.isSafeInteger(mark) || mark<=0 || sampled<mark) return 0
  return Math.max(0,90000-(sampled-mark))
}
export function marginRiskLines(account,symbol,fresh) {
  if (!fresh || !validRisk(account,symbol) || account.status==='clear') return []
  const r=account.risk
  const levels = [['marginCall','补仓预警',r.call],['marginLiquidation','逐仓强平',r.liquidation]]
    .filter(([, ,b]) => b.price!==null)
    .map(([kind,name,b])=>({kind,label:name+(b.direction==='up'?' ↑':' ↓'),price:b.price}))
  const rule=account.callSettings, notice=account.noticeBoundary
  if(rule && Number.isInteger(rule.thresholdPercent) && rule.thresholdPercent!==122 && rule.thresholdPercent>=111 && rule.thresholdPercent<=200 &&
    ['up','down'].includes(notice?.direction) && amount(notice.price) && new Decimal(notice.price).gt(0)){
    levels.push({kind:'marginNotice',label:'自定预警'+(notice.direction==='up'?' ↑':' ↓'),price:notice.price})
  }
  if (amount(account.markPrice) && new Decimal(account.markPrice).gt(0)) levels.push({kind:'mark',label:'标记价',price:account.markPrice})
  return levels
}
export function validTopUp(r,owner,symbol) {
  if (!r || !venueSymbols.margin.includes(symbol) || r.owner!==owner || r.symbol!==symbol || r.wallet!=='margin:'+symbol ||
      !id(r.id) || !seq(r.seq) || !seq(r.policyRevision) || !Number.isSafeInteger(r.createdMs) || !Number.isSafeInteger(r.markTime) ||
      r.markTime>r.createdMs || r.createdMs-r.markTime>90000 || ![r.quotePaid,r.basePaid,r.spotQuoteBefore,r.spotBaseBefore,r.beforeRatio,r.afterRatio,r.markPrice].every(amount)) return false
  const quote=new Decimal(r.quotePaid),base=new Decimal(r.basePaid)
  if (new Decimal(r.markPrice).lte(0) || quote.gt(r.spotQuoteBefore) || base.gt(r.spotBaseBefore) || new Decimal(r.beforeRatio).gt('1.22')) return false
  return r.status==='applied' ? (quote.gt(0)||base.gt(0)) && new Decimal(r.afterRatio).gte('1.50') :
    r.status==='insufficient' && quote.isZero() && base.isZero() && r.beforeRatio===r.afterRatio
}
