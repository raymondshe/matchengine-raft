import Decimal from 'decimal.js'
import {publicFloat} from './floatingPrice.js'
import { channelNames } from './p2pQuote.js'
import { validMerchantNote } from './merchantAdNotes.js'
import { validLimits } from './c2cExperience.js'
import { salePayment } from './payees.js'

const Amount = Decimal.clone({ precision: 48 })
export function expressRequest(side, unit, entered, channel) {
  if (!['buy', 'sell'].includes(side) || !['CNY', 'USDT'].includes(unit) || !Object.prototype.hasOwnProperty.call(channelNames, channel))
    throw Error('请选择买卖方向、币种和支付方式')
  const value = String(entered).trim()
  const pattern = unit === 'CNY' ? /^(?:\d{1,10}(?:\.\d{1,2})?|\.\d{1,2})$/ : /^(?:\d{1,10}(?:\.\d{1,6})?|\.\d{1,6})$/
  if (!pattern.test(value)) throw Error(unit === 'CNY' ? '人民币金额最多两位小数' : 'USDT 数量最多六位小数')
  const amount = new Amount(value)
  if (!amount.gt(0) || amount.gt('1000000000')) throw Error('输入金额超出范围')
  return { side, unit, amount: amount.toFixed(), channel }
}
export function readExpressQuote(reply, owner, input) {
  if (reply?.owner !== owner || !Number.isSafeInteger(reply.serverTime)) throw Error('报价与当前账户不符')
  const q = reply.quote
  if (!q) throw Error(reply.message || '暂无可整笔成交的报价')
  if (!validMerchantNote(q.remarks) || q.autoReply !== undefined || (q.orderLimits !== undefined && !validLimits(q.orderLimits)) || q.asset !== 'USDT' || q.fiatAsset !== 'CNY' || q.side !== input.side || q.unit !== input.unit ||
      q.channel !== input.channel || (q.paymentMinutes != null && ![15, 30, 45, 60].includes(q.paymentMinutes)) || q.amount !== input.amount || q.merchant === owner ||
      !q.ad || !q.id || !q.merchant || typeof q.proof !== 'string' || !q.proof ||
      !Number.isSafeInteger(q.expires) || q.expires <= reply.serverTime) throw Error('报价条款不一致，请重新获取')
  const quantity = new Amount(q.quantity), fiat = new Amount(q.fiat), price = new Amount(q.price)
  if (!quantity.gt(0) || quantity.dp() > 6 || !fiat.gt(0) || fiat.dp() > 2 || !price.gt(0) || price.dp() > 2 ||
      !new Amount(q.bond).gt(0) || !(q.unit === 'CNY' ? fiat : quantity).eq(input.amount) ||
      !quantity.times(price).toDecimalPlaces(2, Decimal.ROUND_HALF_UP).eq(fiat)) throw Error('报价金额核对失败')
  if (q.floatingPrice !== undefined) publicFloat(q.floatingPrice,q.price,reply.serverTime)
  return q
}

const uuid = /^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/i

export function expressPayment(side, sandbox, method, instructions) {
  return side === 'sell' && !sandbox ? salePayment(method, instructions) : {}
}

// Only non-sensitive receipt fields may survive an interrupted app session.
export function publicExpressReceiving(value) {
  if (!value || !uuid.test(value.quoteId || '') || typeof value.listing !== 'string' || !/^[A-Za-z0-9_-]{1,64}$/.test(value.listing) ||
      typeof value.edition !== 'string' || !/^[1-9]\d*$/.test(value.edition) || value.stage !== 'quote' ||
      !['manual', 'saved', 'sandbox'].includes(value.kind) ||
      (value.kind === 'saved' ? !(Number.isSafeInteger(value.revision) && value.revision > 0) : value.revision !== null))
    throw Error('快捷报价的收款核对资料不完整，请重新获取报价')
  const {quoteId, listing, edition, stage, kind, revision} = value
  return {quoteId, listing, edition, stage, kind, revision}
}

export function readProtectedExpressQuote(reply, owner, input, sandbox) {
  const q = readExpressQuote(reply, owner, input)
  const approved = publicExpressReceiving({...q.receiving, quoteId: q.id})
  if (sandbox ? approved.kind !== 'sandbox' : approved.kind === 'sandbox')
    throw Error('快捷报价的收款环境不一致')
  if (!sandbox && input.side === 'sell' && (input.payee
    ? approved.kind !== 'saved' || approved.revision !== input.payee.revision
    : !input.payment || approved.kind !== 'manual'))
    throw Error('快捷报价与所选收款资料不一致')
  return q
}

export function matchesExpressReceiving(ack, expected) {
  if (!ack) return false
  return ['quoteId', 'listing', 'edition', 'stage', 'kind', 'revision'].every(k => ack[k] === expected[k])
}

export function expressReceivingLabel(value) {
  if (!value) return '历史快捷报价'
  const source = value.kind === 'saved' ? '常用收款方式第 ' + value.revision + ' 版'
    : value.kind === 'sandbox' ? '联调通道' : '本单收款说明'
  return (value.stage === 'quote' ? '报价时已核对' : '下单时选定') + ' · ' + source
}
