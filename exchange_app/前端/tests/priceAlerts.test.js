import test from 'node:test'
import assert from 'node:assert/strict'
import {
  alertBody,
  alertPrice,
  validRule,
  validAlertEvent,
  validAlertReference
} from '../utils/priceAlerts.js'
import { nextBucket } from '../utils/chart.js'

test('价格提醒保留八位小数，百分比和市场周期在提交前校验', () => {
  assert.equal(alertPrice('1.234567895'), '1.2345679')
  assert.equal(alertPrice(0.00000001), '0.00000001')
  assert.equal(alertPrice('0.000000001'), '')
  const draft = { condition: 'change_down', value: '0.12500000', frequency: 'daily' }
  assert.equal(alertBody('venue-perp', 'ETHUSDT', '1m', draft).value, '0.125')
  assert.throws(() => alertBody('mark', 'ETHUSDT', '1s', draft))
  assert.throws(() => alertBody('venue-spot', 'ETHUSDT', '1m', { ...draft, value: '100' }))
  assert.throws(() => alertBody('venue-spot', 'ETHUSDT', '1m', { ...draft, frequency: 'other' }))
})
test('复盘记录要求来源、交易对、实际时间和可表示的触发价', () => {
  const openTime = Date.UTC(2025, 1, 1),
    source = 'venue-perp',
    symbol = 'ETHUSDT',
    interval = '1M'
  const common = {
    seq: '8',
    id: 'abcd',
    source,
    symbol,
    interval,
    value: '2000',
    condition: 'above',
    target: '2000'
  }
  assert.ok(
    validRule({
      ...common,
      state: 'active',
      frequency: 'repeat',
      fireCount: 3,
      createdMs: openTime,
      expiresMs: openTime + 86400000
    })
  )
  const event = { ...common, price: '2001', observed: '2001', atMs: openTime + 33, read: false, cursor: '9' }
  assert.ok(validAlertEvent(event))
  assert.equal(validAlertEvent({ ...event, cursor: '-1' }), false)
  const reference = { source, symbol, interval, openTime, price: event.price, label: '触发价' }
  assert.ok(validAlertReference(reference, symbol))
  assert.equal(validAlertReference(reference, 'BTCUSDT'), false)
  assert.equal(nextBucket(openTime, interval), Date.UTC(2025, 2, 1))
})
