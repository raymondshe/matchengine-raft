import assert from 'node:assert/strict'
import test from 'node:test'
import { validExitQuote, validExitReceipt, validExitPage, exitAmount } from '../utils/marginExit.js'
import { receiptFromRoute, receiptQuantity } from '../utils/support.js'
const owner = 'owner',
  id = '80ad7f27-8969-4971-96ff-36cf9eb42901',
  order = '566bcb3c-ff25-4249-9b72-ec12c5a33fcf',
  repayment = 'fa851168-d91b-417f-8fc6-ce6f634206d1'
const request = { mode: 'close', symbol: 'ETH', settle: 'USDT', bandBps: 100, sweep: true }
const quotedMs = 1700000000000
const legs = [
  { asset: 'USDT', free: '50', principal: '150', interest: '0.00000085', ceiling: '150.0000137', tip: '19' },
  { asset: 'ETH', free: '0.15', principal: '0', interest: '0', ceiling: '0', tip: '22' }
]
const trade = {
  side: 'sell',
  quantity: '0.15',
  cash: '299.78',
  price: '1998',
  rate: 1000,
  revision: '1',
  fee: '0.29978',
  levels: 2,
  best: '2000',
  mark: '2000',
  observedMs: quotedMs - 900
}
const terms = {
  request,
  id,
  owner,
  quotedMs,
  expiresMs: quotedMs + 45000,
  legs,
  trade,
  loanTip: '7',
  bnb: { enabled: false },
  xlan: { mode: 'earn' }
}
const quote = { serverMs: quotedMs + 40, terms, stamp: '3'.repeat(64) }
const paid = {
  asset: 'USDT',
  opening: '50',
  principal: '150',
  interest: '0.00000114',
  paid: '150.00000114',
  repayment,
  transferred: '199.48021886',
  remaining: '0',
  tip: '40',
  debit: '40',
  credit: '41'
}
const coin = {
  asset: 'ETH',
  opening: '0.15',
  principal: '0',
  interest: '0',
  paid: '0',
  repayment: null,
  transferred: '0',
  remaining: '0',
  credit: null,
  debit: null,
  tip: '37'
}
const receipt = {
  id,
  owner,
  mode: 'close',
  symbol: 'ETH',
  settle: 'USDT',
  sweep: true,
  createdMs: quotedMs + 1300,
  legs: [paid, coin],
  trade: {
    order,
    side: trade.side,
    quantity: trade.quantity,
    cash: trade.cash,
    price: trade.price,
    rate: trade.rate,
    fee: trade.fee,
    feeAsset: 'USDT',
    revision: trade.revision,
    fills: 2,
    first: '2',
    last: '3'
  }
}
const review = (t) => validExitQuote({ ...quote, terms: t }, owner, request)
test('两档卖出后原币计费、按秒结息再转回现货，两种资产分别守恒', () => {
  assert.ok(review(terms))
  assert.deepEqual(exitAmount(terms, 0), { due: '150.00000085', left: '199.48021915' })
  assert.equal(exitAmount(terms, 0, true).left, '199.4802063')
  assert.equal(exitAmount(terms, 1).left, '0')
  assert.ok(validExitReceipt(receipt, owner, terms))
  for (const change of [
    { paid: '150.00000115' },
    { credit: '39' },
    { debit: '35' },
    { repayment: null },
    { transferred: '199.48021887' },
    { remaining: '1' }
  ])
    assert.equal(validExitReceipt({ ...receipt, legs: [{ ...paid, ...change }, coin] }, owner, terms), false)
})
test('试算严格绑定当前顾客、币对、偏离范围、结算币种和划转选择', () => {
  for (const change of [
    { mode: 'repay' },
    { symbol: 'BTC' },
    { settle: 'ETH' },
    { sweep: false },
    { bandBps: 300 }
  ])
    assert.equal(validExitQuote(quote, owner, { ...request, ...change }), false)
  for (const change of [
    { owner: 'other' },
    { id: 'a' },
    { loanTip: '-1' },
    { expiresMs: quotedMs + 45001 },
    { legs: [legs[1], legs[0]] },
    { legs: [{ ...legs[0], ceiling: '149' }, legs[1]] }
  ])
    assert.equal(review({ ...terms, ...change }), false)
  assert.equal(validExitQuote({ ...quote, serverMs: terms.expiresMs }, owner, request), false)
  assert.equal(validExitQuote({ ...quote, stamp: '1' }, owner, request), false)
})
test('盘口越界、非整手、低于最小委托或手续费差一位均不能确认', () => {
  for (const change of [
    { price: '1979.99' },
    { best: '2020.01' },
    { price: '1998.0001' },
    { quantity: '0.15001' },
    { fee: '0.29978001' },
    { side: 'buy' },
    { cash: '299.69' },
    { levels: 0 },
    { rate: 1001 },
    { quantity: '0.001', cash: '2', fee: '0.002' }
  ])
    assert.equal(review({ ...terms, trade: { ...trade, ...change } }), false)
})
test('回执允许范围内改善成交，不接受超出签名上限的成交额或大额未换结余', () => {
  const improved = (cash, fee, transferred) => ({
    ...receipt,
    trade: { ...receipt.trade, cash, fee },
    legs: [{ ...paid, transferred }, coin]
  })
  assert.ok(validExitReceipt(improved('303', '0.303', '202.69699886'), owner, terms))
  const outside = improved('303.0015', '0.3030015', '202.69849736')
  assert.ok(validExitReceipt(outside, owner))
  assert.equal(validExitReceipt(outside, owner, terms), false)
  assert.equal(review({ ...terms, trade: { ...trade, cash: '300.1', fee: '0.3001' } }), false)
  const req = { ...request, settle: 'ETH' }
  const base = {
    ...terms,
    request: req,
    trade: { ...trade, side: 'buy', best: '2000', price: '2000', cash: '300', fee: '0.00015', levels: 1 }
  }
  const check = (free) =>
    validExitQuote({ ...quote, terms: { ...base, legs: [{ ...legs[0], free }, legs[1]] } }, owner, req)
  assert.ok(check('450.1'))
  assert.equal(check('455.0000137'), false)
})
test('卖空买回按基础币支付手续费，保留最小数量导致的余币', () => {
  const buy = {
    ...trade,
    side: 'buy',
    quantity: '0.1002',
    price: '2000',
    cash: '200.4',
    fee: '0.0001002',
    levels: 1
  }
  const ticket = {
    ...terms,
    trade: buy,
    legs: [
      { ...legs[0], free: '251', principal: '0', interest: '0', ceiling: '0' },
      { ...legs[1], free: '0', principal: '0.1', ceiling: '0.10000001' }
    ]
  }
  assert.ok(review(ticket))
  assert.equal(exitAmount(ticket, 1).left, '0.0000998')
  assert.equal(exitAmount(ticket, 0).left, '50.6')
  assert.equal(review({ ...ticket, trade: { ...buy, fee: '0.2004' } }), false)
})
test('纯还款允许没有盘口，不能夹带交易或更换原始凭证', () => {
  const req = { ...request, mode: 'repay', settle: '', sweep: false }
  const t = { ...terms, request: req, trade: null, legs: [{ ...legs[0], free: '250' }, legs[1]] }
  assert.ok(validExitQuote({ ...quote, terms: t }, owner, req))
  assert.equal(validExitQuote({ ...quote, terms: { ...t, trade } }, owner, req), false)
  assert.equal(validExitReceipt(receipt, owner, t), false)
  assert.equal(validExitReceipt({ ...receipt, createdMs: terms.expiresMs }, owner, terms), false)
  for (const change of [
    { order: 'x' },
    { revision: '2' },
    { first: '4' },
    { fills: 4 },
    { price: '1997' },
    { feeAsset: 'BNB' }
  ])
    assert.equal(
      validExitReceipt({ ...receipt, trade: { ...receipt.trade, ...change } }, owner, terms),
      false
    )
})
test('结算记录按账户与业务编号过滤，分页不使用浮点序号', () => {
  const items = Array.from({ length: 20 }, (_, n) => ({
    ...receipt,
    id: id.slice(0, -2) + String(50 + n),
    seq: String(9007199254741001n - BigInt(n))
  }))
  const page = { owner, scope: 'mine', items, next: items.at(-1).seq }
  assert.ok(validExitPage(page, owner, 'ETH'))
  assert.equal(validExitPage({ ...page, next: items[0].seq }, owner, 'ETH'), false)
  assert.equal(validExitPage({ ...page, scope: 'platform' }, owner), false)
  assert.equal(validExitPage(page, owner, 'BTC'), false)
  const one = { ...page, items: [{ ...receipt, seq: '1' }], next: null }
  for (const ref of [id, repayment, order]) assert.ok(validExitPage(one, owner, '', ref))
  assert.equal(validExitPage(one, owner, '', 'other'), false)
  assert.equal(validExitPage(one, 'another'), false)
  const key = receiptFromRoute({ receiptType: 'margin_exit', reference: id })
  assert.deepEqual(key, { type: 'margin_exit', id })
  assert.equal(receiptQuantity({ key, asset: 'ETH', state: 'closed' }), 'ETH/USDT · 已平仓')
})
