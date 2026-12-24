import test from 'node:test'
import assert from 'node:assert/strict'
import { expiryReference, expiryRelease, validOrderRecord, makeOrderTicket } from '../utils/orderTicket.js'
import { addIceberg, validIceberg } from '../utils/iceberg.js'
import { pegPolicyAllowed, spotPegTerms } from '../utils/spotPeg.js'
import { matchesTradingAck } from '../utils/tradingRequests.js'

const created = 1797172840,
  end = (created + 900) * 1000
const order = {
  id: 'lot',
  seq: '1',
  revision: '0',
  venue: 'spot',
  wallet: 'margin:ETH',
  symbol: 'ETH',
  side: 'sell',
  type: 'limit',
  intent: 'open',
  timeInForce: 'GTD',
  state: 'expired',
  price: '2100',
  quantity: '0.1',
  filled: '0.03',
  remaining: '0.07',
  reserve: '0',
  created,
  goodTillDate: end,
  autoRepayAtCancel: true,
  expiry: { atMs: end + 234, released: '0.07', asset: 'ETH', quantity: '0.07', repaid: '0.05' }
}
const args = {
  venue: 'spot',
  wallet: 'spot',
  symbol: 'ETH',
  side: 'buy',
  type: 'limit',
  price: '2100',
  quantity: '.1',
  policy: 'GTD',
  goodTillDate: end + 715,
  serverNow: created * 1000,
  leverage: 1
}
test('逐仓限价到期回到现货 K 线，原币解冻和自动还款分列', () => {
  assert.ok(validOrderRecord(order))
  assert.equal(expiryReference(order).source, 'venue-spot')
  assert.equal(expiryReference(order).eventTime, end)
  assert.equal(expiryRelease(order), '解冻 0.07 ETH · 其中自动还款 0.05 ETH')
  const buy = {
    ...order,
    wallet: 'spot',
    side: 'buy',
    expiry: { ...order.expiry, released: '147', asset: 'USDT', repaid: '0' }
  }
  assert.ok(validOrderRecord(buy))
  assert.equal(expiryRelease(buy), '解冻 147 USDT')
})
test('拒绝错误的还款归属、解冻币种、数量及时间', () => {
  for (const patch of [
    { repaid: '0.08' },
    { repaid: '1e-2' },
    { released: '0.06' },
    { atMs: end - 1 },
    { asset: 'USDT' },
    { quantity: '0.03' }
  ]) {
    assert.equal(validOrderRecord({ ...order, expiry: { ...order.expiry, ...patch } }), false)
  }
  for (const patch of [
    { type: 'market' },
    { intent: 'close' },
    { wallet: 'spot' },
    { autoRepayAtCancel: false },
    { goodTillDate: end + 1 },
    { state: 'cancelled' }
  ]) {
    assert.equal(expiryReference({ ...order, ...patch }), null)
  }
})
test('现货和逐仓均可选择定时盘口限价，保留服务端秒精度', () => {
  for (const mode of ['PRIMARY_PEG', 'MARKET_PEG']) {
    assert.ok(pegPolicyAllowed(mode, 'GTD'))
    const b = makeOrderTicket({ ...args, spotPeg: spotPegTerms(mode, 1) })
    assert.equal(b.kind, 'spot_peg_order')
    assert.equal(b.goodTillDate, end)
  }
  assert.throws(() => makeOrderTicket({ ...args, goodTillDate: created * 1000 + 600999 }))
  const b = makeOrderTicket({ ...args, wallet: 'margin:ETH', sideEffectType: 'NO_SIDE_EFFECT' })
  assert.equal(b.wallet, 'margin')
  assert.equal(b.goodTillDate, end)
})
test('冰山定时单同时核对展示量、期限和回报时间', () => {
  const body = addIceberg(makeOrderTicket(args), '.05', 10)
  const ack = {
    id: 'one',
    state: 'open',
    timeInForce: 'GTD',
    remaining: '0.1',
    filled: '0',
    goodTillDate: end,
    iceberg: { icebergQty: '0.05', visibleQty: '0.05', hiddenQty: '0.05', parts: 2, part: 1 }
  }
  assert.ok(validIceberg(body, ack))
  assert.ok(matchesTradingAck(body, ack))
  assert.equal(validIceberg(body, { ...ack, timeInForce: 'GTC' }), false)
  assert.equal(matchesTradingAck(body, { ...ack, goodTillDate: end + 1000 }), false)
  assert.throws(() => addIceberg({ ...body, kind: 'order', goodTillDate: null }, '.05', 10))
})
