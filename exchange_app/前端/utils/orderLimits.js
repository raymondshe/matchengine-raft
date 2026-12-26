export const quotaLabels={orders:'活动委托',algo:'条件委托',lists:'组合委托'}
const keys=Object.keys(quotaLabels)
const count=n=>Number.isSafeInteger(n) && n>=0
const revision=s=>typeof s==='string' && /^(0|[1-9]\d{0,18})$/.test(s)
const scope=wallet=>wallet==='futures'?'futures':wallet==='spot'?'spot':'margin'
const sound=n=>n && keys.every(k=>count(n[k]))
const validUsed=(n,wallet)=>sound(n) && n.algo<=n.orders && n.lists<=n.orders && (wallet!=='futures' || n.lists===0)
const validMax=n=>sound(n) && n.orders>0 && n.orders<=100000 && n.algo<=n.orders && n.lists<=n.orders
export function validQuotaRule(rule,wallet,symbol){
  return !!rule && ['BTC','ETH','BNB','SOL'].includes(symbol) && ['spot','futures','margin:'+symbol].includes(wallet) && rule.scope===scope(wallet) && rule.symbol===symbol &&
    revision(rule.revision) && validMax(rule.maximum) && (rule.scope!=='futures' || rule.maximum.lists===0)
}
export function readQuotaPage(page,owner,wallet,symbol){
  if(!owner || page?.owner!==owner || page.wallet!==wallet || page.symbol!==symbol || !Number.isSafeInteger(page.atMs) ||
    !validQuotaRule(page.rule,wallet,symbol) || !validUsed(page.used,wallet) || !sound(page.available) ||
    !keys.every(k=>page.available[k]===Math.max(0,page.rule.maximum[k]-page.used[k]))) throw Error('委托名额与当前账户或交易对不符，请刷新')
  return page
}
export function immediateClose(body){
  return body.kind==='order' && body.venue==='perp' && body.intent==='close' &&
    (body.type==='market' || ['IOC','FOK'].includes(body.timeInForce))
}
const quotaKind=body=>body.kind==='iceberg_order'?'order':['spot_peg_list','spot_trailing_list'].includes(body.kind)?'spot_order_list':['spot_peg_condition','spot_trailing_condition'].includes(body.kind)?'spot_condition':body.kind==='spot_peg_order'?(body.followUp?'spot_order_list':'order'):body.kind
export function requestedSlots(body){
  if(immediateClose(body))return {orders:0,algo:0,lists:0}
  if(body.kind==='perp_conditional')return {orders:1,algo:1,lists:0}
  const spot=quotaKind(body)==='spot_order_list', legs=spot?body.followUp:body.entryExit
  const take=legs?.takeProfit!=null,stop=legs?.stopLoss!=null
  return {orders:1+Number(take)+Number(stop),algo:Number(take && (!spot || legs.takeProfit.execution!=='maker'))+Number(stop),lists:Number(spot)}
}
export function authorizeSlots(body,page){
  const add=requestedSlots(body)
  for(const k of keys) {
    if(add[k]>page.available[k])throw Error(quotaLabels[k]+'名额不足，当前可用 '+page.available[k]+'，本次需 '+add[k])
  }
  return add
}
export function validQuotaReceipt(r,wallet,symbol){
  return validQuotaRule(r,wallet,symbol) && r.wallet===wallet && validUsed(r.usedBefore,wallet) && sound(r.additional) &&
    typeof r.immediateClose==='boolean' && ['order','spot_order_list','spot_condition','position_exit','perp_entry_order','perp_conditional'].includes(r.kind) &&
    keys.every(k=>r.additional[k]<=Math.max(0,r.maximum[k]-r.usedBefore[k])) &&
    (!r.immediateClose || (r.kind==='order' && wallet==='futures' && keys.every(k=>r.additional[k]===0)))
}
export function quotaAck(body,result){
  const r=result?.orderCapacity
  if(r===undefined)return body.orderLimitRevision===undefined
  const wallet=body.venue==='perp'?'futures':body.wallet==='margin'?'margin:'+body.symbol:body.wallet||'spot'
  const add=requestedSlots(body)
  return validQuotaReceipt(r,wallet,body.symbol) && r.kind===quotaKind(body) && r.immediateClose===immediateClose(body) &&
    (body.orderLimitRevision===undefined || r.revision===body.orderLimitRevision) && keys.every(k=>r.additional[k]===add[k])
}
export const quotaPath=(wallet,symbol)=>'/orders/limits?wallet='+encodeURIComponent(wallet)+'&symbol='+encodeURIComponent(symbol)
