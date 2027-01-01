import Decimal from 'decimal.js'
import {publicFloat,sameFloat} from './floatingPrice.js'
import { validMerchantNote } from './merchantAdNotes.js'
import { readExpressQuote } from './c2cExpress.js'
import { channelNames } from './p2pQuote.js'
import { sameLimits, validLimits } from './c2cExperience.js'
const keys = [
  'id',
  'ad',
  'listing',
  'edition',
  'merchant',
  'side',
  'channel',
  'unit',
  'amount',
  'asset',
  'fiatAsset',
  'price',
  'quantity',
  'fiat',
  'bond',
  'paymentMinutes',
  'issued',
  'expires'
]
const Money = Decimal.clone({ precision: 64 })
export function readSelectedOffer(reply, owner, input, ad) {
  const q = readExpressQuote(reply, owner, input)
  if (
    (!!q.floatingPrice !== !!ad.floatingPrice || q.floatingPrice?.basisPoints !== ad.floatingPrice?.basisPoints || q.floatingPrice?.source !== ad.floatingPrice?.source) ||
    q.ad !== ad.id || q.remarks !== ad.remarks || !sameLimits(q.orderLimits, ad.orderLimits) ||
    q.merchant !== ad.owner ||
    q.price !== ad.price ||
    q.paymentMinutes !== ad.paymentMinutes ||
    !q.listing ||
    !/^[1-9]\d*$/.test(q.edition) ||
    q.issued !== reply.serverTime ||
    q.expires - q.issued !== 60000 ||
    (ad.methods?.length ? !ad.methods.includes(q.channel) : q.channel !== '') ||
    new Money(q.bond).lt(input.minBond) ||
    new Money(q.quantity).lt(ad.minimum) ||
    new Money(q.quantity).gt(ad.maximum)
  )
    throw Error('服务器报价与所选广告不一致，请刷新大厅')
  return q
}
export function publicOfferTerms(quote) {
  if (!quote || !keys.every((k) => Object.prototype.hasOwnProperty.call(quote, k)))
    throw Error('广告报价条款不完整')
  const terms = Object.fromEntries(keys.map((k) => [k, quote[k]]))
  if (!validMerchantNote(quote.remarks)) throw Error('商家交易条款无效，请重新报价')
  if (quote.remarks !== undefined) terms.remarks = quote.remarks
  if (quote.orderLimits !== undefined) {
    if (!validLimits(quote.orderLimits)) throw Error('广告成交条件无效，请重新报价')
    terms.orderLimits = { min: quote.orderLimits.min, max: quote.orderLimits.max }
  }
  if (quote.floatingPrice !== undefined) terms.floatingPrice = publicFloat(quote.floatingPrice,quote.price,quote.issued)
  return terms
}
export function takeOffer(quote, receiving) {
  const approved = publicOfferTerms(quote)
  return {
    kind: 'c2c_take_offer',
    ad: quote.ad,
    quoteId: quote.id,
    offerQuote: quote.proof,
    channel: quote.channel,
    expectedPrice: quote.price,
    quantity: quote.quantity,
    approved,
    ...receiving
  }
}
export function selectedReceiptMatches(q, approved) {
  return (
    !!q &&
    !!approved &&
    validMerchantNote(q.remarks) && q.remarks === approved.remarks &&
    keys.every((k) => q[k] === approved[k]) && sameFloat(q.floatingPrice,approved.floatingPrice) && sameLimits(q.orderLimits, approved.orderLimits) &&
    Number.isSafeInteger(q.accepted) &&
    q.issued <= q.accepted &&
    q.accepted < q.expires
  )
}
export function selectedReceiptValid(r) {
  const q = r?.offerQuote
  if (q === undefined) return true
  if (
    !q ||
    !['sell', 'buy'].includes(r.adSide) ||
    !q.id ||
    !q.listing ||
    !q.merchant ||
    (q.channel !== '' && !Object.prototype.hasOwnProperty.call(channelNames, q.channel)) ||
    !Number.isSafeInteger(q.expires) ||
    !Number.isSafeInteger(q.paymentMinutes) ||
    ![15, 30, 45, 60].includes(q.paymentMinutes) ||
    q.ad !== r.ad || q.remarks !== r.remarks ||
    q.listing !== r.listing ||
    q.edition !== String(r.adEdition) ||
    q.price !== r.price ||
    q.quantity !== r.quantity ||
    q.fiat !== r.fiat ||
    q.paymentMinutes !== r.paymentMinutes ||
    q.side !== (r.adSide === 'sell' ? 'buy' : 'sell') ||
    (q.channel === '' ? '转账' : channelNames[q.channel]) !== r.method ||
    !['CNY', 'USDT'].includes(q.unit) ||
    q.amount !== (q.unit === 'CNY' ? r.fiat : r.quantity)
  )
    return false
  try {
    return (
      q.asset === 'USDT' &&
      q.fiatAsset === 'CNY' &&
      new Money(q.bond).gt(0) &&
      Number.isSafeInteger(q.issued) &&
      q.expires - q.issued === 60000 &&
      selectedReceiptMatches(q, q) &&
      new Money(q.quantity).times(q.price).toDecimalPlaces(2, Decimal.ROUND_HALF_UP).eq(q.fiat)
    )
  } catch {
    return false
  }
}
