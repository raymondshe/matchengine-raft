import test from 'node:test'
import assert from 'node:assert/strict'
import { conditionTicket, conditionPoint, conditionWindow, newCondition } from '../utils/spotConditions.js'
import { fillReference, referenceForFrame } from '../utils/orderTicket.js'

const args = () => {
  const draft = newCondition()
  Object.assign(draft, { quantity: '.0123' })
  Object.assign(draft.takeProfit, { price: '1987.21' })
  Object.assign(draft.stopLoss, { trigger: '2010', price: '2050.99', timeInForce: 'FOK' })
  return { draft, side: 'buy', symbol: 'ETH', wallet: 'spot', last: '2000' }
}

test('a buy OCO reserves the larger exact notional and keeps the maker out of trigger input', () => {
  const a = args(),
    ticket = conditionTicket(a)
  assert.equal(ticket.reserved, '25.227177')
  assert.deepEqual(ticket.body.takeProfit, { execution: 'maker', price: '1987.21' })
  assert.deepEqual(ticket.body.stopLoss, {
    execution: 'limit',
    trigger: '2010',
    price: '2050.99',
    timeInForce: 'FOK'
  })
  assert.equal(ticket.asset, 'USDT')
  a.draft.mode = 'stopLoss'
  a.draft.stopLoss.execution = 'market'
  assert.deepEqual(conditionTicket(a).body.stopLoss, {
    execution: 'market',
    trigger: '2010',
    price: '2050.99'
  })
  assert.equal(conditionTicket(a).body.takeProfit, undefined)
})
test('sell thresholds use actual trade direction and a single shared base-asset quantity', () => {
  const a = args()
  a.wallet = 'margin'
  a.side = 'sell'
  assert.throws(() => conditionTicket(a), /高于/)
  a.draft.takeProfit.price = '2020'
  a.draft.stopLoss.trigger = '1900'
  a.draft.stopLoss.price = '1889'
  assert.equal(conditionTicket(a).reserved, '.0123'.replace(/^\./, '0.'))
  assert.equal(conditionTicket(a).asset, 'ETH')
  a.draft.takeProfit.execution = 'limit'
  a.draft.takeProfit.trigger = '2010'
  a.draft.takeProfit.price = '1980'
  assert.throws(() => conditionTicket(a), /OCO/)
  a.draft.mode = 'takeProfit'
  a.replace = 'old-id'
  assert.equal(conditionTicket(a).body.replace, 'old-id')
})
test('rejects missing site trades, incorrect precision, failed minimum and immediate triggers', () => {
  for (const [modify, message] of [
    [(a) => (a.last = null), /尚无/],
    [(a) => (a.draft.quantity = '.00012'), /数量/],
    [(a) => (a.draft.quantity = '.0001'), /5 USDT/],
    [(a) => (a.draft.stopLoss.trigger = '2000'), /高于/],
    [(a) => (a.draft.takeProfit.price = '1990.001'), /价格|执行价/],
    [(a) => (a.draft.stopLoss.timeInForce = 'GTX'), /有效方式/]
  ]) {
    const a = args()
    modify(a)
    assert.throws(() => conditionTicket(a), message)
  }
})
test('review follows actual millisecond print into second, calendar week and UTC month bars', () => {
  const ts = Date.UTC(2024, 2, 1, 0, 0, 39, 961),
    row = {
      symbol: 'ETH',
      referencePrice: '1989',
      referenceAt: ts - 41000,
      observedPrice: '2017',
      observedAt: ts
    }
  const quote = conditionPoint(row, true)
  assert.equal(referenceForFrame(quote, 'venue-spot', '1s').openTime, ts - 961)
  assert.equal(referenceForFrame(quote, 'venue-spot', '1w').openTime, Date.UTC(2024, 1, 26))
  assert.equal(referenceForFrame(quote, 'venue-spot', '1M').openTime, Date.UTC(2024, 2, 1))
  assert.equal(
    referenceForFrame(conditionPoint(row, false), 'venue-spot', '1M').openTime,
    Date.UTC(2024, 1, 1)
  )
  assert.equal(referenceForFrame(quote, 'spot', '1h'), null)
  assert.equal(referenceForFrame({ ...quote, eventTime: null }, 'venue-spot', '1h'), null)
})

test('review ranges frame the observed second, clamp a fresh trade to server-known history and cover leap day', () => {
  const at = Date.UTC(2024, 2, 1, 0, 0, 4, 260),
    point = { eventTime: at, windowStart: at - 821 }
  const life = conditionWindow(point, 'life', at + 2000)
  assert.equal(life.frame, '1s')
  assert.equal(life.start, Date.UTC(2024, 2, 1, 0, 0, 3))
  assert.equal(life.end, at)
  const days = conditionWindow(point, 'day', at + 1000)
  assert.equal(days.start, Date.UTC(2024, 1, 29, 0, 0, 4))
  assert.equal(days.end, at + 1000)
  const minutes = conditionWindow(point, 'quarterHour', at + 86400000)
  assert.equal(minutes.frame, '1m')
  assert.equal(minutes.end, at + 900000)
  assert.equal(conditionWindow({ eventTime: at }, 'life'), null)
})

test('a selected execution stays on its venue and millisecond across seconds, weeks and calendar months', () => {
  const at = Date.UTC(2024, 1, 29, 23, 59, 59, 987)
  const fill = { seq: '9007199254741019', atMs: at, orderTime: at - 9000,
    role: 'maker', price: '20.12345678', quantity: '0.5', amount: '10.06172839' }
  for (const venue of ['spot', 'perp']) {
    const point = fillReference(fill, 'ETHUSDT', venue)
    assert.equal(point.price, fill.price)
    assert.equal(point.eventTime, at)
    assert.equal(referenceForFrame(point, 'venue-' + venue, '1s').openTime, at - 987)
    assert.equal(referenceForFrame(point, 'venue-' + venue, '1w').openTime, Date.UTC(2024, 1, 26))
    assert.equal(referenceForFrame(point, 'venue-' + venue, '1M').openTime, Date.UTC(2024, 1, 1))
    assert.equal(referenceForFrame(point, 'venue-mark', '1m'), null)
    assert.equal(conditionWindow(point, 'life', at + 1000).label, '下单至成交')
  }
  assert.equal(fillReference(fill, 'BTCUSDT', 'mark'), null)
  assert.equal(fillReference(fill, 'ETHBTC', 'spot'), null)
  assert.equal(fillReference({ ...fill, amount: '10' }, 'ETHUSDT', 'perp'), null)
  assert.equal(fillReference({ ...fill, orderTime: at + 1 }, 'ETHUSDT', 'perp').windowStart, null)
})
