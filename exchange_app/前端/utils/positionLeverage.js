import Decimal from 'decimal.js'
const Units=Decimal.clone({precision:50})
export const levels=[1,2,3,5,10]
export const deltaLabel={add:'需追加',remove:'取回',keep:'保持不变'}
const money=n=>typeof n==='string' && /^(0|[1-9]\d{0,18})(\.\d{1,8})?$/.test(n)
const price=n=>n===null || (money(n) && n!=='0')
const positive=n=>money(n) && n!=='0'
const op=id=>typeof id==='string' && /^[a-f0-9-]{36}$/.test(id)
const timestamp=t=>Number.isSafeInteger(t) && t>0
const side=v=>['short','long'].includes(v)
const pair=s=>['BTC','ETH','SOL','BNB'].includes(s)
function balances(r,prev,free,allowShort=false) {
  if(!money(prev) || !money(free) || !positive(r.marginAfter) || !money(r.amount) || !price(r.triggerAfter))return false
  const delta=new Units(r.marginAfter).minus(prev)
  if(r.release!==delta.lt(0) || r.direction!==(delta.lt(0)?'remove':delta.gt(0)?'add':'keep') || !delta.abs().eq(r.amount))return false
  if(allowShort)return r.freeAfter===null && r.quote===null && !!r.blocked
  return money(r.freeAfter) && new Units(free).minus(delta).eq(r.freeAfter)
}
export function verifyLeverageQuote(q,owner,contract,target,release) {
  const p=q?.proposal
  if(!p || q.owner!==owner || q.contract!==contract || !side(q.side) || !pair(q.symbol) ||
    !levels.includes(q.leverage) || !levels.includes(target) || p.target!==target || q.leverage===target ||
    typeof release!=='boolean' || release!==p.release || (release && target<=q.leverage) ||
    !q.mark?.fresh || !positive(q.mark.price) || !positive(q.quantity) || !price(q.ownTrigger) ||
    !positive(p.initial) || !timestamp(q.serverMs) || !timestamp(p.expiresMs) ||
    p.expiresMs<=q.serverMs || p.expiresMs-q.serverMs>60000 ||
    !balances(p,q.margin,q.free,!!p.blocked))return false
  const initial=new Units(q.quantity).times(q.mark.price).div(target).toDecimalPlaces(8,Units.ROUND_CEIL)
  return initial.eq(p.initial) && (p.blocked?typeof p.blocked==='string':/^[a-f0-9]{64}$/.test(p.quote))
}
export function leverageAction(q) {
  const {target,release,expiresMs,quote}=q.proposal
  return {kind:'position_leverage',contract:q.contract,target,release,expiresMs,quote}
}
export function leverageReceipt(r,owner,contract='',q=null) {
  if(!op(r?.id) || r.owner!==owner || !r.contract || (contract && r.contract!==contract) || !timestamp(r.createdMs) ||
      !levels.includes(r.previous) || !levels.includes(r.target) || r.previous===r.target ||
      !side(r.side) || !pair(r.symbol) || !positive(r.quantity) || !positive(r.mark) || !price(r.triggerBefore) ||
      (r.release && r.target<r.previous) || (r.direction==='keep'?r.movement!==null:!/^[1-9]\d*$/.test(r.movement)) ||
      !balances(r,r.marginBefore,r.freeBefore))return false
  if(!q)return true
  return r.previous===q.leverage && r.marginBefore===q.margin && r.freeBefore===q.free &&
    r.symbol===q.symbol && r.side===q.side && r.quantity===q.quantity && r.mark===q.mark.price &&
    r.triggerBefore===q.ownTrigger && ['target','release','direction','amount','marginAfter','freeAfter','triggerAfter'].every(k=>r[k]===q.proposal[k])
}
