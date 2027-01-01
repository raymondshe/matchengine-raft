import test from 'node:test'
import assert from 'node:assert/strict'
import { matchesOrderQuantity, validPrevention, checkPrevention } from '../utils/selfTrade.js'
import { makeOrderTicket, validOrderRecord, referenceForFrame, validOrigin } from '../utils/orderTicket.js'
import { referencePoint } from '../components/chart/orderReference.js'
import { conditionTicket, newCondition, conditionWindow } from '../utils/spotConditions.js'
import { bucketStart, chartDate, preferredChartZone } from '../utils/chart.js'

const leg = (id, side, before, prevented, after, released) => ({
  id,
  side,
  wallet: 'spot',
  asset: side === 'buy' ? 'USDT' : 'ETH',
  before,
  prevented,
  after,
  released,
  repaid: '0',
  loanReceipt: null
})
const row = {
  owner: 'u',
  id: 'event-1',
  seq: '9007199254740993',
  symbol: 'ETH',
  venue: 'spot',
  mode: 'DECREMENT',
  price: '1990',
  takerLimit: '2005',
  overlap: '0.03',
  createdMs: 1795299000123,
  taker: leg('t', 'buy', '0.03', '0.03', '0', '60.15'),
  maker: leg('m', 'sell', '0.1', '0.03', '0.07', '0.03'),
  oco: null
}
test('decrement quantities and protected records are scoped to the account and the requested order', () => {
  assert.ok(validPrevention(row, 'u', 'm'))
  assert.ok(validPrevention(row, 'u', 't'))
  assert.equal(validPrevention(row, 'other', 'm'), false)
  assert.equal(validPrevention(row, 'u', 'other'), false)
  for (const bad of [
    { seq: 1 },
    { takerLimit: '1989.99' },
    { taker: { ...row.taker, loanReceipt: 'unrelated' } },
    { maker: { ...row.maker, repaid: '0.01' } },
    { mode: 'EXPIRE_MAKER' },
    { overlap: '0.02999999' },
    { maker: { ...row.maker, after: '0.1' } },
    { taker: { ...row.taker, asset: 'ETH' } },
    { venue: 'perp' }
  ])
    assert.equal(validPrevention({ ...row, ...bad }, 'u'), false)
  assert.ok(matchesOrderQuantity('0.03', '0.01', '0.08', '0.12'))
  assert.equal(matchesOrderQuantity('0.11', '0.01', '0.08', '0.12'), false)
})
test('order and condition confirmations retain the selected venue policy and original quantities', () => {
  assert.equal(checkPrevention('spot', 'DECREMENT'), 'DECREMENT')
  assert.throws(() => checkPrevention('perp', 'DECREMENT'))
  assert.throws(() => checkPrevention('spot', 'NONE'))
  const body = makeOrderTicket({
    symbol: 'ETH',
    venue: 'spot',
    wallet: 'spot',
    side: 'buy',
    type: 'limit',
    policy: 'GTC',
    price: '2000',
    quantity: '.1',
    leverage: 1,
    selfTradePreventionMode: 'EXPIRE_BOTH'
  })
  assert.equal(body.selfTradePreventionMode, 'EXPIRE_BOTH')
  const d = newCondition({
    quantity: '0.1',
    preventedQuantity: '0.04',
    selfTradePreventionMode: 'EXPIRE_TAKER',
    stopLoss: { execution: 'limit', trigger: '2100', price: '2080', timeInForce: 'GTC' }
  })
  assert.equal(d.quantity, '0.06')
  const q = conditionTicket({ draft: d, side: 'buy', symbol: 'ETH', wallet: 'spot', last: '2000' })
  assert.equal(q.body.selfTradePreventionMode, 'EXPIRE_TAKER')
  const item = {
    id: 'a',
    seq: '1',
    revision: '0',
    venue: 'spot',
    wallet: 'spot',
    type: 'limit',
    side: 'buy',
    intent: 'open',
    state: 'expired_in_match',
    symbol: 'ETH',
    quantity: '0.1',
    filled: '0.04',
    remaining: '0',
    preventedQuantity: '0.06',
    price: '1990',
    reserve: '0',
    created: 1,
    timeInForce: 'GTC'
  }
  assert.ok(validOrderRecord(item))
  assert.equal(validOrderRecord({ ...item, filled: '0.1' }), false)
})
test('the prevention price marker uses the event bucket and never attaches to a neighbouring candle', () => {
  const p = {
    source: 'venue-spot',
    symbol: 'ETHUSDT',
    interval: '1m',
    field: 'cursor',
    openTime: 1795299000000,
    eventTime: 1795299000123,
    price: '1990',
    eventKind: 'prevention',
    label: '防护相遇价'
  }
  assert.equal(conditionWindow(p, 'quarterHour', p.eventTime + 900000).label, '防护前后 15 分钟')
  assert.ok(validOrigin(p, 'ETH'))
  const hour = referenceForFrame(p, 'venue-spot', '1h')
  assert.equal(hour.label, '防护相遇价')
  assert.equal(referenceForFrame(p, 'mark', '1h'), null)
  const candle = { timestamp: p.openTime }
  assert.equal(referencePoint([{ timestamp: p.openTime - 60000 }], p.openTime, p.price), null)
  assert.equal(referencePoint([candle], p.openTime, p.price).value, 1990)
})

test('receipt and candle retain the same local date when replaying a protection near UTC midnight', () => {
  const at = Date.UTC(2026, 10, 21, 22, 43, 33, 215)
  for (const [saved, expected] of [
    [{ zone: 'UTC' }, '2026-11-21 22:43'],
    [{ zone: 'Asia/Shanghai' }, '2026-11-22 06:43'],
    [{}, '2026-11-22 06:43']
  ]) {
    const zone = preferredChartZone(saved)
    assert.equal(chartDate(at, zone), expected)
    assert.equal(chartDate(bucketStart(at, '1m'), zone), expected)
  }
})
