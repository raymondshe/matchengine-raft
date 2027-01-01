import Decimal from 'decimal.js'
import { walletForBasis } from '../../shared/security/spot-basis.js'
import { venueSymbols } from './venueMarkets.js'

const amount = /^(?:0|-?[1-9]\d*)(?:\.\d{1,8})?$|^-0\.\d{1,8}$/
const seq = (s) => typeof s === 'string' && /^[1-9]\d{0,18}$/.test(s)
const decimal = (s) => typeof s === 'string' && amount.test(s)
export function beforeMovement(after,delta) {
  return new Decimal(after).minus(delta).toFixed()
}
export function validJournalPage(page,owner,wallet,asset) {
  if (!page || page.owner !== owner || page.wallet !== wallet || page.asset !== asset || !Array.isArray(page.items)) return false
  if (!Array.isArray(page.pockets) || !page.pockets.every(w=>w && typeof w.wallet==='string' && typeof w.asset==='string' &&
      decimal(w.free) && decimal(w.held) && !w.free.startsWith('-') && !w.held.startsWith('-'))) return false
  let previous = ''
  for (const r of page.items) {
    if (!r || !seq(r.seq) || (previous && (r.seq.length>previous.length || (r.seq.length===previous.length && r.seq>=previous))) ||
        typeof r.wallet !== 'string' || typeof r.asset !== 'string' || (wallet && (r.wallet!==wallet || r.asset!==asset)) ||
        ![r.free_delta,r.held_delta,r.free_after,r.held_after].every(decimal) || r.free_after.startsWith('-') ||
        r.held_after.startsWith('-') || typeof r.reason !== 'string' || typeof r.ref !== 'string' || !Number.isSafeInteger(r.created)) return false
    previous=r.seq
  }
  return page.next === null || (seq(page.next) && page.next === previous)
}
// A receipt names an immutable transfer. The journal's cursor is exclusive and
// must stay a string even on devices that lose precision above 2^53.
export function repaymentAnchor(movement, batch, wallet, asset) {
  if (batch==='notice-'+movement && seq(movement) && new Decimal(movement).lte('9223372036854775807') &&
      typeof wallet==='string' && /^[A-Za-z0-9:_-]{1,64}$/.test(wallet) && typeof asset==='string' && /^[A-Z0-9]{1,16}$/.test(asset)) {
    return {notice:true,seq:movement,wallet,asset,before:movement==='9223372036854775807'?'':new Decimal(movement).plus(1).toFixed()}
  }
  if(batch==='route-'+movement && walletForBasis(wallet,asset)){
    const point=repaymentAnchor(movement,'notice-'+movement,wallet,asset)
    return point?{...point,basis:true}:null
  }
  if(batch==='basis-'+movement && wallet==='spot' && venueSymbols.spot.includes(asset)) {
    const p=repaymentAnchor(movement,'notice-'+movement,wallet,asset)
    return p?{...p,basis:true}:null
  }
  const reinvest = typeof batch==='string' && /^(roll|payout|resub)-([a-f0-9-]{36})$/.exec(batch)
  if(reinvest){
    if(wallet!==(reinvest[1]==='roll'?'earn':'spot'))return null
    const point=repaymentAnchor(movement,reinvest[2],'spot',asset)
    return point?{...point,wallet,batch:null,reference:reinvest[2],reason:reinvest[1]==='payout'?'活期奖励到账':'活期奖励复投'}:null
  }
  const transfer = typeof batch==='string' && /^(debit|credit)-([a-f0-9-]{36})$/.exec(batch)
  if (transfer) {
    if (!['spot','funding','futures'].includes(wallet) && !venueSymbols.margin.some(s => wallet==='margin:'+s && (asset==='USDT'||asset===s))) return null
    if (wallet==='futures' && !['BNB','USDT'].includes(asset)) return null
    const p = repaymentAnchor(movement,transfer[2],'funding',asset)
    return p ? {...p,wallet,batch:null,reference:transfer[2],reason:transfer[1]==='debit'?'账户划出':'账户划入'} : null
  }
  const cover = typeof batch==='string' && /^cover-([a-f0-9-]{36})$/.exec(batch)
  if(cover){
    if(asset!=='USDT'||!['spot','funding','futures'].includes(wallet))return null
    const point=repaymentAnchor(movement,cover[1],'funding',asset)
    return point ? {...point,wallet,batch:null,reference:cover[1],reason:wallet==='futures'?'资金费补足划入':'资金费补足划出'} : null
  }
  const loan = typeof batch === 'string' && /^(borrow|repay)-([a-f0-9-]{36})$/.exec(batch)
  if (loan) {
    if (!venueSymbols.margin.some(s=>wallet==='margin:'+s && (asset===s || asset==='USDT'))) return null
    const point = repaymentAnchor(movement, loan[2], wallet, asset)
    if (!point || point.reference) return null
    return { ...point, reference:loan[2], batch:null, reason:loan[1]==='borrow'?'逐仓借款':'逐仓还款' }
  }
  if (!seq(movement) || new Decimal(movement).gt('9223372036854775807') ||
      typeof batch !== 'string' || !/^[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(batch) ||
      (!['spot','funding'].includes(wallet) && !venueSymbols.margin.some(s => wallet === 'margin:' + s)) ||
      (asset !== 'USDT' && !venueSymbols.margin.includes(asset))) return null
  return {
    seq: movement, batch, wallet, asset,
    reason: wallet.startsWith('margin:') ? '逐仓还款' : '多账户还款划出',
    before: movement === '9223372036854775807' ? '' : new Decimal(movement).plus(1).toFixed()
  }
}
export function matchesRepayment(page, anchor) {
  const line = page.items[0]
  if(anchor.notice)return page.items.length===1 && line.seq===anchor.seq && line.wallet===anchor.wallet && line.asset===anchor.asset
  return page.items.length === 1 && line.seq === anchor.seq &&
    (anchor.reference ? line.ref === anchor.reference : line.repayment_batch === anchor.batch) &&
    line.reason === anchor.reason && line.wallet === anchor.wallet && line.asset === anchor.asset
}
