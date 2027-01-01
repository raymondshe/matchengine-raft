import {validInviteEffect} from './invite.js'
import {validVipEffect} from './vip.js'
import {validXlanEffect} from './xlan.js'
import Decimal from 'decimal.js'
import {quantityStep} from './venueMarkets.js'

const Amount=Decimal.clone({precision:60})
const validRate=n=>Number.isSafeInteger(n) && n>=0 && n<=1_000_000
const amount=s=>typeof s==='string' && /^(?:0|[1-9]\d*)(?:\.\d{1,8})?$/.test(s)
export function validFeeRates(r){
  return !!r && typeof r.revision==='string' && /^(0|[1-9]\d{0,18})$/.test(r.revision) &&
    validRate(r.makerPpm) && validRate(r.takerPpm) && (r.revision!=='0'||(r.makerPpm===0 && r.takerPpm===0))
}
export const feePercent=ppm=>validRate(ppm)?new Amount(ppm).div(10000).toFixed()+'%':'—'
export function feeRatesText(r){
  return validFeeRates(r)?'挂单 '+feePercent(r.makerPpm)+' · 吃单 '+feePercent(r.takerPpm):'费率待同步'
}
export function feeEstimate(r,body,price){
  if(!validFeeRates(r))throw Error('交易费率尚未同步，请刷新行情')
  const q=new Amount(body.quantity),p=new Amount(price),cash=q.times(p).toDecimalPlaces(8,Decimal.ROUND_DOWN)
  const incomingBase=body.venue==='spot' && body.side==='buy'
  const basis=incomingBase?q:cash
  const estimate=ppm=>basis.times(ppm).div(1e6).toDecimalPlaces(8,Decimal.ROUND_DOWN).toFixed()
  let reserve='0'
  if(body.venue==='perp' && body.intent!=='close'){
    const step=new Amount(quantityStep('perp',body.symbol))
    const perLot=step.times(p).times(Math.max(r.makerPpm,r.takerPpm)).div(1e6).toDecimalPlaces(8,Decimal.ROUND_UP)
    reserve=perLot.times(q).div(step).toDecimalPlaces(8,Decimal.ROUND_UP).toFixed()
  }
  return {rates:{...r},asset:incomingBase?body.symbol:'USDT',maker:estimate(r.makerPpm),taker:estimate(r.takerPpm),reserve}
}
export function validFillFee(f){
  return !!f && typeof f.revision==='string' && /^[1-9]\d{0,18}$/.test(f.revision) &&
    ['ETH','BTC','SOL','BNB','USDT'].includes(f.asset) && validRate(f.ratePpm) && amount(f.paid) && amount(f.waived) &&
    (!f.vip || validVipEffect(f)) &&
    (!f.invite || validInviteEffect(f)) &&
    (!f.xlan || (validXlanEffect(f.xlan,f.paid) && (f.xlan.state==='bnb')===!!f.bnbDiscount)) &&
    (!f.bnbDiscount || (validBnbDiscount(f.bnbDiscount) && (f.bnbDiscount.wallet!=='futures' || f.waived===f.bnbDiscount.usdtWaived) && (f.bnbDiscount.state==='applied'
      ? f.asset==='BNB' && f.paid===f.bnbDiscount.quotedBnb
      : f.asset===f.bnbDiscount.standardAsset && f.paid===(f.bnbDiscount.usdtPaid ?? f.bnbDiscount.standard))))
}

const positiveId = s => typeof s === 'string' && /^[1-9]\d{0,18}$/.test(s)
const reasons = {
  balance: '现货可用 BNB 不足', price: '折算行情未更新', precision: '折算金额低于有效记账精度',
  chain: '相关资产正在核对', capacity: '账户达到记账上限', restricted: '账户资金受限', expired: '超过逐仓结算期限'
}
export function validBnbDiscount(d) {
  const futures = d?.wallet==='futures'
  if (!d || !['applied','pending','standard'].includes(d.state) || !['ETH','BNB','BTC','SOL','USDT'].includes(d.standardAsset) ||
      (!futures && d.wallet !== 'spot') || d.discountPercent !== (futures ? 10 : 25) || !positiveId(d.preference) ||
      ![d.standard,d.quotedBnb,d.assetRate,d.bnbRate].every(amount) || !new Amount(d.standard).gt(0) ||
      !Number.isSafeInteger(d.atMs) || d.atMs<=0 || ![d.assetObservedMs,d.bnbObservedMs].every(n=>Number.isSafeInteger(n) && n>=0 && n<=d.atMs) ||
      ![d.paymentMovement,d.refundMovement].every(id=>id===null || positiveId(id))) return false
  if (futures && (d.standardAsset!=='USDT' || d.assetRate!=='1' || d.assetObservedMs!==0 || d.refundMovement!==null ||
      ![d.usdtPaid,d.usdtWaived].every(amount) || d.state==='pending' || d.settledMs!==d.atMs ||
      (d.state==='applied' ? d.usdtPaid!=='0' || d.usdtWaived!=='0' : !new Amount(d.usdtPaid).plus(d.usdtWaived).eq(d.standard)))) return false
  if (d.rateBasis!==(d.standardAsset==='BNB'?'identity':'USDT')) return false
  const original = new Amount(d.standard).times(d.assetRate)
  const base = new Amount(d.bnbRate)
  const units = base.isZero() ? new Amount(0) : original.div(base).times(futures ? '0.9' : '0.75').toDecimalPlaces(8,Decimal.ROUND_HALF_UP)
  const expected = units.times(base).gt(original) || units.gt('92233720368.54775807') ? '0' : units
  if (!units.isFinite() || !new Amount(d.quotedBnb).eq(expected)) return false
  if (d.rateBasis==='identity' && (d.assetRate!=='1' || d.bnbRate!=='1' || d.assetObservedMs || d.bnbObservedMs)) return false
  if (d.state === 'pending') return d.reason==='' && d.settledMs===null && new Amount(d.quotedBnb).gt(0) && d.paymentMovement===null && d.refundMovement===null
  if (!Number.isSafeInteger(d.settledMs) || d.settledMs<d.atMs) return false
  if (d.state === 'standard') return Object.prototype.hasOwnProperty.call(reasons,d.reason) && !d.paymentMovement && !d.refundMovement
  return d.reason==='' && new Amount(d.quotedBnb).gt(0) && !!d.paymentMovement
}
export function paidFeeText(f) {
  return Array.isArray(f?.paidByAsset) && f.paidByAsset.length
    ? f.paidByAsset.map(v=>v.amount+' '+v.asset).join(' + ')
    : f.paid+' '+f.asset
}
export function bnbFeeNote(d) {
  if (!d) return ''
  const original=d.standard+' '+d.standardAsset
  if (d.wallet==='futures') {
    if (d.state==='applied') return '合约实付 '+d.quotedBnb+' BNB，原手续费 '+original
    const reason=d.reason==='balance'?'合约可用 BNB 不足':reasons[d.reason]
    return (reason || '原币结算')+'，实付 '+d.usdtPaid+' USDT'+(d.usdtWaived!=='0'?'，减免 '+d.usdtWaived+' USDT':'')
  }
  if (d.state==='standard') return (reasons[d.reason] || '原币结算')+'，实付 '+original
  if (d.state==='pending') return '逐仓已扣 '+original+'，待从现货结算 '+d.quotedBnb+' BNB'
  return '现货实付 '+d.quotedBnb+' BNB'+(d.refundMovement?'，逐仓已返还 ':'，原手续费 ')+original
}

export function validFuturesFeeReceipt(receipt, order, fill) {
  if (!receipt || receipt.order!==order || receipt.fill!==fill || !positiveId(fill) ||
      !validBnbDiscount(receipt.discount) || receipt.discount.wallet!=='futures' ||
      !Array.isArray(receipt.movements) || receipt.movements.length>3) return false
  const seen = new Set(), ids = new Set()
  for (const m of receipt.movements) {
    if (!positiveId(m.seq) || ids.has(m.seq) || seen.has(m.kind) ||
        ![m.freeDelta,m.heldDelta].every(s=>typeof s==='string' && /^-?(?:0|[1-9]\d*)(?:\.\d{1,8})?$/.test(s))) return false
    ids.add(m.seq); seen.add(m.kind)
    const free=new Amount(m.freeDelta), held=new Amount(m.heldDelta)
    if (!m.balance || ![m.balance.freeBefore,m.balance.freeAfter,m.balance.heldBefore,m.balance.heldAfter].every(amount) ||
        !free.plus(m.balance.freeBefore).eq(m.balance.freeAfter) || !held.plus(m.balance.heldBefore).eq(m.balance.heldAfter)) return false
    if (m.kind==='BNB抵扣成交手续费') {
      if (m.asset!=='BNB' || m.seq!==receipt.discount.paymentMovement || !held.isZero() || !free.neg().eq(receipt.discount.quotedBnb)) return false
    } else if (m.kind==='成交手续费') {
      if (m.asset!=='USDT' || !held.isZero() || !free.lt(0) || !free.neg().eq(receipt.discount.usdtPaid)) return false
    } else if (m.kind!=='成交释放预留手续费' || m.asset!=='USDT' || !free.gt(0) || !free.neg().eq(held)) return false
  }
  return seen.has('BNB抵扣成交手续费')===(receipt.discount.state==='applied') &&
    seen.has('成交手续费')===new Amount(receipt.discount.usdtPaid).gt(0)
}
