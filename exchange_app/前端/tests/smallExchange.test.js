import test from 'node:test'
import assert from 'node:assert/strict'
import {
  validOptions,
  validBatch,
  validSmallQuote,
  validSmallHistory,
  smallSource,
  sumSmall,
  validPending,
  smallCommand
} from '../utils/smallExchange.js'
import { receiptNames, receiptFromRoute, receiptQuantity } from '../utils/support.js'

const id = (n) => '00000000-0000-4000-a000-' + String(n).padStart(12, '0')
const owner = id(1),
  at = 1797114500000
const params = { wallet: 'spot', target: 'BNB', ceiling: 20 }
const selection = {
  ...params,
  items: [
    { asset: 'USDT', free: '3', held: '0' },
    { asset: 'ETH', free: '0.002', held: '0.0001' }
  ]
}
const quote = {
  kind: 'convert_small',
  owner,
  id: id(2),
  ...params,
  feeBps: 200,
  issuedMs: at,
  expiresMs: at + 10000,
  proof: 'YWJj.' + 'b'.repeat(43),
  atMs: null,
  nextMs: null,
  items: [
    {
      asset: 'USDT',
      pay: '3',
      fromPrice: '1',
      toPrice: '400',
      fromMarkMs: at,
      toMarkMs: at - 12,
      gross: '0.0075',
      fee: '0.00015',
      receive: '0.00735',
      fill: null
    },
    {
      asset: 'ETH',
      pay: '0.002',
      fromPrice: '2000',
      toPrice: '400',
      fromMarkMs: at - 32,
      toMarkMs: at - 12,
      gross: '0.01',
      fee: '0.0002',
      receive: '0.0098',
      fill: null
    }
  ],
  gross: '0.0175',
  fee: '0.00035',
  receive: '0.01715'
}
const r = {
  ...quote,
  proof: undefined,
  atMs: at + 100,
  nextMs: at + 3600100,
  items: quote.items.map((l, i) => ({ ...l, fill: id(10 + i) }))
}
const page = { owner, scope: 'mine', items: [r], next: null }
test('资产清单核对账户、目标、重复币种与排除原因', () => {
  const options = {
    owner,
    ...params,
    feeBps: 200,
    serverMs: at,
    nextMs: 0,
    items: [
      { ...selection.items[0], estimate: '0.00735', value: '3' },
      { asset: 'ETH', free: '0', held: '0.002', reason: '暂无可用余额' }
    ]
  }
  assert.equal(validOptions(options, owner, params), true)
  for (const fix of [
    { owner: id(3) },
    { target: 'BTC' },
    { wallet: 'margin' },
    { feeBps: 201 },
    { items: [options.items[0], options.items[0]] },
    { items: [{ asset: 'XLAN', free: '2', held: '0', reason: '暂停' }] },
    { items: [{ ...options.items[0], value: '20' }] }
  ])
    assert.equal(validOptions({ ...options, ...fix }, owner, params), false)
})
test('小额兑换逐币复算费用、价格、筛选门槛与有效期', () => {
  assert.equal(validSmallQuote(quote, owner, selection), true)
  for (const fix of [
    { fee: '0.00036' },
    { feeBps: 199 },
    { expiresMs: at + 10001 },
    { proof: '' },
    { items: quote.items.slice().reverse() },
    { items: [{ ...quote.items[0], fromPrice: '1.1' }, quote.items[1]] },
    { items: [quote.items[0], { ...quote.items[1], fromMarkMs: at - 90001 }] },
    { items: [quote.items[0], { ...quote.items[1], toMarkMs: at - 15 }] }
  ])
    assert.equal(validSmallQuote({ ...quote, ...fix }, owner, selection), false)
  for (const fix of [{ held: '17' }, { free: '2' }, { asset: 'XLAN' }])
    assert.equal(
      validSmallQuote(quote, owner, {
        ...selection,
        items: [{ ...selection.items[0], ...fix }, selection.items[1]]
      }),
      false
    )
})
test('小额兑换按单币截取到八位，批次求和不再舍入', () => {
  const line = {
    ...quote.items[0],
    toPrice: '60000',
    pay: '1',
    gross: '0.00001666',
    receive: '0.00001633',
    fee: '0.00000033'
  }
  const q = {
    ...quote,
    target: 'BTC',
    items: [line],
    fee: line.fee,
    gross: line.gross,
    receive: line.receive
  }
  const sel = { ...params, target: 'BTC', items: [{ asset: 'USDT', free: '1', held: '0' }] }
  assert.ok(validSmallQuote(q, owner, sel))
  assert.equal(sumSmall([line, line, line], 'receive'), '0.00004899')
  const bad = { ...line, receive: '0.00001634', fee: '0.00000032' }
  assert.equal(validSmallQuote({ ...q, items: [bad], receive: bad.receive, fee: bad.fee }, owner, sel), false)
})
test('一张回执只接受原报价、对应成交和正确的下次兑换时点', () => {
  assert.ok(validBatch(r, owner, quote))
  for (const fix of [
    { id: id(30) },
    { wallet: 'funding' },
    { nextMs: r.nextMs + 1 },
    { atMs: r.expiresMs },
    { items: [r.items[0], { ...r.items[1], fill: r.items[0].fill }] }
  ])
    assert.equal(validBatch({ ...r, ...fix }, owner, quote), false)
  assert.ok(validSmallHistory(page, owner, r.items[0].fill))
  for (const fix of [{ scope: 'platform' }, { items: [r, r] }, { next: '0' }, { owner: id(9) }])
    assert.equal(validSmallHistory({ ...page, ...fix }, owner), false)
  assert.equal(validSmallHistory(page, owner, id(32)), false)
})
test('核对原请求、转入合约和客服选单均绑定原回执', () => {
  const p = { owner, nonce: 'a'.repeat(32), key: 'nonce', selection, quote, body: smallCommand(quote) }
  assert.ok(validPending(p, owner))
  assert.equal(validPending({ ...p, body: { ...p.body, quote: id(43) } }, owner), false)
  assert.equal(validPending(p, id(42)), false)
  assert.deepEqual(smallSource(page, owner, r.id, 'BNB'), { id: r.id, asset: 'BNB', amount: r.receive })
  assert.equal(smallSource(page, owner, r.items[1].fill, 'BNB'), null)
  assert.equal(smallSource(page, owner, r.id, 'USDT'), null)
  const key = receiptFromRoute({ receiptType: 'convert_small', reference: r.id })
  assert.equal(receiptNames[key.type], '小额兑换凭证')
  assert.equal(receiptQuantity({ key, amount: r.receive, asset: 'BNB' }), '现货到账 0.01715 BNB')
})
