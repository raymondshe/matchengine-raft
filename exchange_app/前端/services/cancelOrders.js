import {marginSymbol,venueSymbols} from '../utils/venueMarkets.js'
import Decimal from 'decimal.js'
import { useBatchSubmission } from './batchSubmission.js'

const Amount = Decimal.clone({ precision: 48 })
export const cancelWallets = { spot: '现货', ...Object.fromEntries(venueSymbols.margin.map(s=>['margin:'+s,s+' 逐仓'])), futures: 'U 本位合约' }
export const cancelSides = { all: '双向', buy: '买入', sell: '卖出' }
export const cancelCategories = { all: '全部委托', orders: '普通委托', conditions: '条件单' }
export const cancelKinds = { order: '普通委托', spot_condition: '现货或逐仓条件单', conditional_open:'条件开仓', entry_exit: '开仓止盈止损', fixed: '固定止盈止损', trailing: '跟踪止损' }
export const cancelSymbols = ['BTC', 'ETH', 'BNB', 'SOL']
const owns = (obj,key) => Object.prototype.hasOwnProperty.call(obj,key)
const count = n => Number.isSafeInteger(n) && n >= 0
const decimal = v => typeof v === 'string' && /^(0|[1-9]\d*)(\.\d{1,8})?$/.test(v)
const integer = v => typeof v === 'string' && /^(0|[1-9]\d{0,18})$/.test(v)
const id = v => typeof v === 'string' && /^[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(v)
const asset = v => [...cancelSymbols, 'USDT'].includes(v)
export const sameScope = (a,b) => !!a && !!b && ['wallet','symbol','side','category'].every(k => a[k] === b[k])
export function validScope(s) {
  return !!s && owns(cancelWallets,s.wallet) && owns(cancelSides,s.side) && owns(cancelCategories,s.category) &&
    (s.symbol === 'all' || cancelSymbols.includes(s.symbol)) && (!marginSymbol(s.wallet) || ['all',marginSymbol(s.wallet)].includes(s.symbol))
}
function amounts(values, keys) {
  return Array.isArray(values) && new Set(values.map(v=>v?.asset)).size===values.length &&
    values.every(v=>asset(v?.asset) && keys.every(k=>decimal(v[k])))
}
export function validCancelOrderQuote(q, owner, scope=q?.scope) {
  if (!owner || q?.owner!==owner || !id(q.id) || !validScope(q.scope) || !sameScope(scope,q.scope) ||
    !count(q.serverTime) || !count(q.expiresMs) || q.expiresMs<=q.serverTime ||
    ![q.orders,q.conditions,q.count].every(count) || q.orders+q.conditions!==q.count ||
    !amounts(q.assets,['reserved','repayCap']) || q.assets.some(a=>new Amount(a.repayCap).gt(a.reserved))) return false
  if (q.count===0) return q.authorization===null && q.assets.length===0
  const a=q.authorization, t=a?.terms, p=t?.preview
  return !!t && /^[a-f0-9]{64}$/.test(a.signature) && t.id===q.id && t.expiresMs===q.expiresMs &&
    sameScope(t.scope,q.scope) && t.reviewed===q.count && [t.orders,t.spotPlans,t.exitPlans,t.revision].every(integer) &&
    (t.sizeRevision===undefined || integer(t.sizeRevision)) &&
    (t.listRevision===undefined || (integer(t.listRevision) && t.listRevision!=='0')) &&
    p?.orders===q.orders && p.conditions===q.conditions && p.assets?.length===q.assets.length &&
    q.assets.every((v,i)=>['asset','reserved','repayCap'].every(k=>v[k]===p.assets[i]?.[k]))
}
export function validCancelResult(r, owner, key) {
  const t=r?.result
  return !!owner && r?.owner===owner && id(key) && r.id===key && validScope(r.scope) && count(r.createdMs) &&
    [r.reviewed,t?.count,t?.orders,t?.conditions].every(count) && t.count<=r.reviewed && t.count===t.orders+t.conditions &&
    amounts(t.assets,['released','repaid','available']) && t.assets.every(a=>new Amount(a.released).eq(new Amount(a.available).plus(a.repaid)))
}
export function validCancelDetail(r, owner, key) {
  return r?.viewer===owner && validCancelResult({...r.batch,result:r.result},owner,key) && Array.isArray(r.items) &&
    r.items.every(i=>owns(cancelKinds,i?.kind) && id(i.id) && (i.order===null || id(i.order)) && cancelSymbols.includes(i.symbol) &&
      ['buy','sell'].includes(i.side) && asset(i.asset) && [i.filled,i.released,i.repaid].every(decimal) &&
      (i.quantity===null || decimal(i.quantity)) && (i.loanReceipt===null || id(i.loanReceipt)) &&
      (i.proceedsReturn==null || (r.batch.scope.wallet==='spot' && i.kind==='order' && i.side==='buy' &&
        i.proceedsReturn.asset===i.symbol && decimal(i.proceedsReturn.amount) && new Amount(i.proceedsReturn.amount).gt(0) &&
        new Amount(i.proceedsReturn.amount).lte(i.filled) && integer(i.proceedsReturn.movement) && i.proceedsReturn.movement!=='0')))
}
export function useCancelOrders(owner,deps) {
  return useBatchSubmission(owner,deps,{
    label:'批量撤单',prefix:'exchange.cancelOrders.v1.',command:'cancel_all_orders',receipt:'/orders/cancel-all/receipt',
    lookupBody:(id,abandon)=>({id,abandon}),matchId:true,newKey:q=>q.id,validQuote:validCancelOrderQuote,validResult:validCancelResult
  })
}
