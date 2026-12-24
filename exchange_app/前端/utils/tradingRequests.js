import {hasTrail} from './spotTrailing.js'
import {pegPolicyAllowed, validSpotPeg, samePegTerms, hasPegLeg} from './spotPeg.js'
import {validQuoteReceipt} from './quoteMarket.js'
import { pendingFingerprint } from './pending.js'
import { matchesOrderQuantity } from './selfTrade.js'
import { validPricing } from './priceMatch.js'
import { preferredChartZone } from './chart.js'
import { validOrigin } from './orderTicket.js'
import { quotaAck } from './orderLimits.js'
import { validProceedsList } from './spotConditions.js'

export function tradeIntentKey(body) {
  const sorted = JSON.stringify(body, (_key, value) =>
    value && typeof value === 'object' && !Array.isArray(value)
      ? Object.fromEntries(
          Object.keys(value)
            .sort()
            .map((k) => [k, value[k]])
        )
      : value
  )
  return pendingFingerprint(sorted)
}
import {matchesConditional} from './perpConditions.js'
import {entryAck} from './entryExits.js'

import {matchesBalanceProof} from './balanceSize.js'
import {validIceberg} from './iceberg.js'
const immediateOrders = ['order','iceberg_order','spot_peg_order','spot_peg_list','spot_trailing_list','spot_order_list','perp_entry_order']
export function isTradingRequest(body) {
  if (body?.kind === 'balance_order') return immediateOrders.includes(body.orderKind) && !!body.balanceLimit
  return immediateOrders.includes(body?.kind) || ['perp_conditional','cancel_perp_conditional','cancel_order'].includes(body?.kind)
}
// Authentication and payment credentials never belong to an order ticket.
function containsPrivateFields(value) {
  if (!value || typeof value !== 'object') return false
  return Object.entries(value).some(
    ([k, v]) =>
      /^(?:password|email|token|session|authorization|verification|deviceKey|payAccounts|bankAccount)$/i.test(
        k
      ) || containsPrivateFields(v)
  )
}
export function matchesTradingAck(body, result, owner) {
  if (!isTradingRequest(body) || !result) return false
  if (body.chartPrice?.field==='drawing' || result.chartPrice?.field==='drawing') {
    const expected=body.chartPrice, actual=result.chartPrice
    if (!validOrigin(actual,body.symbol) || !validOrigin(expected,body.symbol) ||
        !['field','source','interval','openTime','price','symbol'].every(k=>expected[k]===actual[k]) ||
        !['tool','point','atMs'].every(k=>expected.drawing?.[k]===actual.drawing?.[k])) return false
  }
  if (body.kind==='balance_order') {
    const {balanceSizing,...execution}=result
    return matchesBalanceProof(balanceSizing,body) && balanceSizing.quantity===(body.quantity??result.quoteOrder?.sizedBase) &&
      balanceSizing.feeRevision===body.feeRevision && (!body.priceMatch || balanceSizing.price===result.pricing?.price) &&
      (!body.pegPriceType || balanceSizing.price===result.spotPeg?.peggedPrice) && matchesTradingAck({...body,kind:body.orderKind},execution,owner)
  }
  if (result.balanceSizing!=null) return false
  if (body.followUp?.sizing==='proceeds' || result.followUp?.sizing==='proceeds' || result.followUp?.proceeds!=null) {
    const follow=result.followUp
    if (body.followUp?.sizing!=='proceeds' || follow?.sizing!=='proceeds' || follow.symbol!==body.symbol ||
        follow.owner!==owner || follow.id!==result.id || !validProceedsList(follow) || follow.working.filled!==result.filled ||
        ['takeProfit','stopLoss'].some(k=>body.followUp[k] ? !follow[k] ||
          Object.entries(body.followUp[k]).some(([key,value])=>follow[k][key]!==value) : follow[k]!=null)) return false
  }
  if(body.kind==='iceberg_order') {
    if(!body.icebergQty || !validIceberg(body,result))return false
  }else if(result.iceberg!=null||body.icebergQty!=null)return false
  if(['order','iceberg_order','spot_peg_order','spot_peg_list','spot_trailing_list','spot_order_list','perp_entry_order','perp_conditional'].includes(body.kind) && !quotaAck(body,result))return false
  if (body.kind === 'perp_conditional') return matchesConditional(body,result,owner)
  if (body.kind === 'cancel_perp_conditional') return result.ok===true && result.id===body.id && result.owner===owner
  if (body.kind === 'cancel_order') return result.ok === true
  if(['spot_peg_list','spot_trailing_list'].includes(body.kind) && ((body.kind==='spot_trailing_list' ? !hasTrail(body.followUp) : !hasPegLeg(body.followUp) || hasTrail(body.followUp)) || ['takeProfit','stopLoss'].some(k=>{
    const actual=result.followUp?.[k], leg=body.followUp[k]
    if(!leg)return actual!=null
    return !actual || !samePegTerms(actual,leg) || ['execution','trigger','price','timeInForce','trailingDelta'].some(f=>(actual[f] ?? null)!==(leg[f] ?? null))
  })))return false
  if (body.kind==='spot_peg_order' || (['spot_peg_list','spot_trailing_list'].includes(body.kind) && body.pegPriceType)) {
    const policy=body.type==='limit_maker'?'POST_ONLY':body.timeInForce || 'GTC'
    if (body.venue!=='spot' || !['limit','limit_maker'].includes(body.type) || !pegPolicyAllowed(body.pegPriceType,policy) || result.timeInForce!==policy ||
        !validSpotPeg(result.spotPeg,body.symbol,body.side,body) || result.spotPeg.submittedPrice!==body.price) return false
  } else if(result.spotPeg!=null) return false
  const quoted = body.quoteOrderQty !== undefined
  if (quoted && (body.kind!=='order' || body.venue!=='spot' || body.type!=='market' || body.quantity!==undefined ||
      !validQuoteReceipt(result.quoteOrder,body.symbol,body.side) || result.quoteOrder.requested!==body.quoteOrderQty ||
      result.quoteOrder.baseFilled!==result.filled || result.quoteOrder.maxSellQuantity!==(body.maxSellQuantity ?? null) ||
      result.timeInForce!=='IOC' || !['filled','expired','expired_in_match'].includes(result.state))) return false
  if (!quoted && result.quoteOrder!=null) return false
  return (
    typeof result.id === 'string' &&
    !!result.id &&
    ['open', 'filled', 'expired', 'cancelled', 'expired_in_match'].includes(result.state) &&
    typeof result.filled === 'string' &&
    typeof result.remaining === 'string' &&
    (body.kind !== 'perp_entry_order' || entryAck(body,result,owner)) &&
    ((body.kind !== 'spot_order_list' && !body.followUp) ||
      (result.followUp?.id === result.id && result.followUp?.owner === owner)) &&
    matchesOrderQuantity(result.filled, result.remaining, result.preventedQuantity ?? '0', quoted ? result.quoteOrder.sizedBase : body.quantity) &&
    (!body.priceMatch || validPricing(result.pricing, body.symbol, body.side, body.priceMatch)) &&
    (!body.selfTradePreventionMode || result.selfTradePreventionMode === body.selfTradePreventionMode) &&
    (body.timeInForce !== 'GTD' ||
      (result.goodTillDate === body.goodTillDate && result.timeInForce === 'GTD'))
  )
}

// The app writes the confirmed trading intent only. The surrounding form includes
// the session, live quote and account profile and must never be serialized.
export function tradingJournal(origin, storage) {
  const key = (owner) => 'exchange.trade.requests.v1.' + pendingFingerprint(JSON.stringify([origin, owner]))
  const active = new Set()
  const handle = (owner, nonce) => owner + '/' + nonce
  function all(owner) {
    if (!owner) return []
    const rows = storage.get(key(owner))
    return Array.isArray(rows)
      ? rows.filter((r) => r?.owner === owner && typeof r.nonce === 'string' && isTradingRequest(r.body))
      : []
  }
  function write(owner, rows) {
    if (rows.length) storage.set(key(owner), rows)
    else storage.remove(key(owner))
  }
  function reserve(owner, body, nonce, keyOfCommand, zone) {
    if (!owner || !isTradingRequest(body) || !nonce) throw Error('缺少可核对的交易请求')
    if (containsPrivateFields(body)) throw Error('委托请求中含有账户验证或收付款资料')
    const rows = all(owner)
    const intent = tradeIntentKey(body)
    const old = rows.find((e) => e.nonce === nonce || e.intent === intent)
    if (old && (old.nonce !== nonce || old.intent !== intent)) throw Error('原编号对应另一笔交易请求')
    const entry = old || {
      owner,
      body: JSON.parse(JSON.stringify(body)),
      nonce,
      key: keyOfCommand,
      zone: preferredChartZone({ zone }),
      intent,
      created: Date.now()
    }
    if (!old) write(owner, [...rows, entry])
    return entry
  }
  function complete(entry) {
    write(
      entry.owner,
      all(entry.owner).filter((e) => e.nonce !== entry.nonce || e.key !== entry.key)
    )
  }
  return {
    all,
    reserve,
    complete,
    visible: (owner) => all(owner).filter((e) => !active.has(handle(owner, e.nonce))),
    sending(entry) {
      const k = handle(entry.owner, entry.nonce)
      if (active.has(k)) return false
      active.add(k)
      return true
    },
    settled(entry) {
      active.delete(handle(entry.owner, entry.nonce))
    },
    backoff(entry, until) {
      write(
        entry.owner,
        all(entry.owner).map((e) => (e.nonce === entry.nonce ? { ...e, retryAt: until } : e))
      )
    }
  }
}
export function checkTradingReceipt(reply, entry) {
  if (
    !reply ||
    reply.owner !== entry.owner ||
    reply.operation !== entry.nonce ||
    !['missing', 'posted', 'abandoned'].includes(reply.status) ||
    (reply.status === 'posted'
      ? !matchesTradingAck(entry.body, reply.item, entry.owner)
      : reply.item !== null)
  )
    throw Error('原回报与当前账户或已确认的委托不一致')
  return reply
}
