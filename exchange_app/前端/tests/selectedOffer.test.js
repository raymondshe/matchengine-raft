import test from 'node:test'
import assert from 'node:assert/strict'
import {
  readSelectedOffer,
  publicOfferTerms,
  selectedReceiptValid,
  selectedReceiptMatches,
  takeOffer
} from '../utils/selectedOffer.js'
const ad = {
  id: 'ad-1',
  owner: 'merchant',
  price: '7',
  minimum: '.99',
  maximum: '.999999',
  methods: ['wechat'],
  paymentMinutes: 15
}
const input = { side: 'buy', unit: 'CNY', amount: '7', channel: 'wechat', minBond: '100' }
const quote = {
  id: 'quote-1',
  ad: 'ad-1',
  listing: 'listing-1',
  edition: '1',
  merchant: 'merchant',
  side: 'buy',
  channel: 'wechat',
  unit: 'CNY',
  amount: '7',
  asset: 'USDT',
  fiatAsset: 'CNY',
  price: '7',
  quantity: '0.999999',
  fiat: '7',
  bond: '100',
  paymentMinutes: 15,
  issued: 150000,
  expires: 210000,
  nick: '商户',
  proof: 'signed-receipt'
}
const read = (q = quote, who = 'buyer', intent = input, offer = ad) =>
  readSelectedOffer({ owner: 'buyer', serverTime: 150000, quote: q }, who, intent, offer)
test('下单确认和回执逐字核对公开条款，公开报价拒收自动回复', () => {
  const remarks = '第一行\n第二行 💬'
  const q = { ...quote, remarks }, selected = { ...ad, remarks }
  assert.equal(read(q, 'buyer', input, selected), q)
  assert.equal(takeOffer(q, {}).approved.remarks, remarks)
  const receipt = { ...q, accepted: q.issued + 1 }
  assert.equal(selectedReceiptMatches(receipt, publicOfferTerms(q)), true)
  assert.equal(selectedReceiptMatches(receipt, publicOfferTerms(quote)), false)
  for (const changed of [{ ...q, remarks: '已修改' }, quote, { ...q, autoReply: '仅限订单买卖双方' }])
    assert.throws(() => read(changed, 'buyer', input, selected))
})
test('同一版广告的成交条件从报价保留到授权回执，旧报价及条件变化需重新确认',()=>{
  const l={min:0,max:0}, q={...quote,orderLimits:l}
  assert.equal(read(q,'buyer',input,{...ad,orderLimits:{...l}}),q)
  assert.throws(()=>read(q))
  assert.throws(()=>read(quote,'buyer',input,{...ad,orderLimits:l}))
  assert.deepEqual(takeOffer(q,{}).approved.orderLimits,l)
  assert.equal(selectedReceiptMatches({...q,accepted:q.issued+1},publicOfferTerms(q)),true)
  assert.equal(selectedReceiptMatches({...q,accepted:q.issued+1},publicOfferTerms(quote)),false)
})
test('指定广告、担保、设备账户及有效期逐项核对，兼容历史转账广告', () => {
  assert.equal(read(), quote)
  for (const patch of [
    { ad: 'other' },
    { price: '7.01' },
    { edition: '0' },
    { listing: '' },
    { amount: '6.99' },
    { quantity: '1' },
    { bond: '99' },
    { paymentMinutes: 30 },
    { issued: 149999 },
    { expires: 210001 },
    { channel: 'bank' }
  ])
    assert.throws(() => read({ ...quote, ...patch }))
  assert.throws(() => read(quote, 'another'))
  const generic = { ...quote, channel: '' }
  assert.equal(read(generic, 'buyer', { ...input, channel: '' }, { ...ad, methods: [] }), generic)
})
test('创建、丢失响应恢复和历史回执只用原来的公开金额', () => {
  const approved = publicOfferTerms({ ...quote, payment: 'private-recipient' })
  assert.ok(!('proof' in approved) && !('nick' in approved) && !('payment' in approved))
  assert.throws(() => publicOfferTerms({ id: quote.id }))
  const command = takeOffer(quote, {})
  assert.deepEqual(command.approved, approved)
  assert.equal(command.offerQuote, quote.proof)
  const result = { ...approved, accepted: 150126 }
  const row = {
    ad: quote.ad,
    listing: quote.listing,
    adEdition: 1,
    price: quote.price,
    quantity: quote.quantity,
    fiat: quote.fiat,
    paymentMinutes: 15,
    adSide: 'sell',
    method: '微信支付',
    offerQuote: result
  }
  assert.ok(selectedReceiptValid(row))
  assert.ok(selectedReceiptValid({ id: 'order-before-upgrade' }))
  for (const patch of [
    { fiat: '7.01' },
    { edition: '2' },
    { channel: 'changed' },
    { accepted: 149999 },
    { accepted: 210000 }
  ]) {
    assert.equal(selectedReceiptValid({ ...row, offerQuote: { ...result, ...patch } }), false)
    assert.equal(selectedReceiptMatches({ ...result, ...patch }, approved), false)
  }
  assert.equal(selectedReceiptValid({ ...row, offerQuote: null }), false)
})
