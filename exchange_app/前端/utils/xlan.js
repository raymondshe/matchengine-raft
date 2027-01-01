import Decimal from 'decimal.js'
import {validControls,validBudgetProof} from './xlanRules.js'

const Units = Decimal.clone({ precision: 60 })
const money = n => typeof n === 'string' && /^(0|[1-9]\d{0,11})(\.\d{1,8})?$/.test(n)
const seq = n => typeof n === 'string' && /^[1-9]\d{0,18}$/.test(n)
const receipt = id => typeof id === 'string' && /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(id)
export const xlanStates = {
  earned: '已累积', spent: '已抵扣', bnb: 'BNB 设置优先',
  price: '缺少有效行情', dust: '低于记账精度', cap: '已达发行上限'
}
export const xlanModes = { off: '关闭', earn: '只累积', auto: '自动抵扣' }
export const xlanNotes = {
  off: '保留已有余额。后续成交不再发放或使用星澜币。',
  earn: '按每笔实收手续费折算值的 5% 累积 XLAN，保留已有余额。',
  auto: '消耗 XLAN 抵扣单笔手续费，最多返还 20% 到资金账户。余额不足时按可用额度返还，无法抵扣时按 5% 累积。'
}

export function validXlanEffect(x, paid) {
  if (!x || !receipt(x.id) || !Object.prototype.hasOwnProperty.call(xlanStates,x.state) || !money(paid) || paid==='0' ||
      typeof x.delta!=='string' || !money(x.delta.replace(/^-/,''))
      || !money(x.refund) || new Units(x.refund).times(5).gt(paid)) return false
  if(x.state==='earned') return new Units(x.delta).gt(0) && x.refund==='0'
  if(x.state==='spent') return new Units(x.delta).lt(0) && new Units(x.refund).gt(0)
  return x.delta==='0' && x.refund==='0'
}

export function validXlanPage(r,owner,reference='') {
  const supply=r?.supply
  if(!owner || r?.owner!==owner || !validControls(r) || !Object.prototype.hasOwnProperty.call(xlanModes,r.mode) || !supply ||
    (r.revision!=='0' && !seq(r.revision)) || r.earnPercent!==5 || r.refundPercent!==20 ||
    ![r.earned,r.spent,r.available,supply.issued,supply.burned,supply.cap,supply.circulating].every(money) ||
    !money(r.locked??'0') || !money(r.total??r.available) || !new Units(r.available).plus(r.locked??'0').eq(r.total??r.available) ||
    !new Units(r.earned).minus(r.spent).eq(r.total??r.available) || !new Units(supply.issued).minus(supply.burned).eq(supply.circulating) ||
    new Units(r.total??r.available).gt(supply.circulating) || new Units(supply.issued).gt(supply.cap) ||
    !Array.isArray(r.items) || r.items.length>20 || new Set(r.items.map(x=>x?.id)).size!==r.items.length ||
    (r.next!==null && (!seq(r.next) || r.items.length!==20))) return false
  return r.items.every(x=>{
    if (!validXlanEffect(x,x?.paid) || !receipt(x.order) || !seq(x.fill) || !Number.isSafeInteger(x.created) || x.created<=0 ||
        !['earn','auto'].includes(x.mode) || !money(x.rate) || !money(x.balanceAfter) ||
        (reference && x.id!==reference && x.order!==reference) || !['ETH','SOL','BTC','BNB'].includes(x.symbol) ||
        !['buy','sell'].includes(x.side) || !['open','close'].includes(x.intent) ||
        (x.venue==='spot' ? !['spot','margin:'+x.symbol].includes(x.wallet) : (x.venue!=='perp' || x.wallet!=='futures')) ||
        x.feeAsset!==(x.venue==='spot' && x.side==='buy'?x.symbol:'USDT')) return false
    if(!validBudgetProof(x)) return false
    if(x.state==='spent') return x.mode==='auto' && new Units(x.refund).times(x.rate).toDecimalPlaces(8,Decimal.ROUND_UP).eq(new Units(x.delta).negated())
    if(x.state==='earned') return new Units(x.delta).times(20).lte(new Units(x.paid).times(x.rate))
    return true
  })
}

export function xlanLabel(fee) {
  const x=fee?.xlan
  if (!validXlanEffect(x,fee?.paid)) return ''
  if(x.state==='earned') return '累积 +'+x.delta+' XLAN'
  if(x.state==='spent') return '抵扣 '+x.delta.slice(1)+' XLAN · 返还 '+x.refund+' '+fee.asset
  return '星澜币 · '+xlanStates[x.state]
}
