import test from 'node:test'
import assert from 'node:assert/strict'
import { effectScope, shallowRef } from 'vue'
import { useAccountMarkers } from '../services/chartAccount.js'
import { ChartViewport } from '../components/chart/viewport.js'
import {
  accountMarkerPage,
  accountSide,
  countAccountTrades,
  samePrice,
  workingLevels
} from '../utils/accountChart.js'

const query = {
  account: 'spot',
  source: 'venue-spot',
  symbol: 'ETHUSDT',
  interval: '1m',
  times: [0, 60000]
}
const totals = { trades: '9007199254740993', baseVolume: '0.00000001', quoteVolume: '0.01' }
const response = {
  ...query,
  revision: '9',
  tag: 'a'.repeat(64),
  markers: [{ time: 0, buy: totals, sell: { ...totals, trades: '2' } }]
}
test('private candle aggregates and conditionals belong to the requested wallet, interval and candle opens', () => {
  const page = accountMarkerPage(response, query)
  assert.equal(countAccountTrades(page.markers), '9007199254740995')
  assert.equal(accountMarkerPage({ ...response, unchanged: true }, query, page), page)
  for (const change of [
    { symbol: 'BTCUSDT' },
    { account: 'margin' },
    { source: 'venue-perp' },
    { interval: '1M' },
    { markers: [{ time: 1, buy: totals }] },
    { markers: [response.markers[0], response.markers[0]] },
    { markers: [{ time: 0 }] },
    { markers: [{ time: 0, buy: { ...totals, trades: '0' } }] },
    { unchanged: true, revision: '10' }
  ])
    assert.throws(() => accountMarkerPage({ ...response, ...change }, query, page))
})
test('working lines group only open remaining size by exact side and price', () => {
  const make = (side, price, remaining, state = 'open') => ({
    side,
    price,
    remaining,
    quantity: '3',
    state
  })
  assert.deepEqual(
    workingLevels([
      make('sell', '100.010', '0.00000001'),
      make('sell', '100.01', '0.00000002'),
      make('buy', '100.01', '1.1'),
      make('buy', '99', '1', 'cancelled'),
      make('sell', '101', '0')
    ]),
    [
      { side: 'sell', price: '100.01', remaining: '0.00000003', orders: 2 },
      { side: 'buy', price: '100.01', remaining: '1.1', orders: 1 }
    ]
  )
  assert.equal(samePrice('92233720368.54775807', '92233720368.54775806'), false)
  assert.deepEqual(
    ['buy', 'sell'].flatMap((s) => ['open', 'close'].map((i) => accountSide(s, i, 'futures'))),
    ['开多', '平空', '开空', '平多']
  )
  assert.equal(accountSide('buy', 'open', 'margin'), '买入')
})

function chartSession(t, opens) {
  const scope = effectScope(),
    times = shallowRef(opens),
    token = shallowRef('session-a')
  const context = shallowRef({
    source: 'venue-spot',
    account: 'spot',
    owner: 'first',
    symbol: 'ETHUSDT',
    interval: '1m',
    version: 1
  })
  const calls = [],
    waiters = []
  const request = (path, method, query) =>
    new Promise((resolve) => {
      assert.equal(path, '/klines/mine')
      assert.equal(method, 'POST')
      assert.equal('owner' in query || 'token' in query, false)
      const call = {
        query,
        reply: (revision, tag, markers) =>
          resolve({
            source: query.source,
            account: query.account,
            symbol: query.symbol,
            interval: query.interval,
            revision,
            tag: tag.repeat(64),
            ...(markers ? { markers } : { unchanged: true })
          })
      }
      if (waiters.length) waiters.shift()(call)
      else calls.push(call)
    })
  const marks = scope.run(() =>
    useAccountMarkers(context, times, shallowRef('1'), {
      request,
      refresh: () => Promise.resolve(),
      token
    })
  )
  t.after(() => scope.stop())
  return {
    context,
    times,
    token,
    marks,
    request: () =>
      new Promise((resolve) => {
        if (calls.length) resolve(calls.shift())
        else waiters.push(resolve)
      })
  }
}
const settled = () => new Promise((resolve) => setImmediate(resolve))
const flow = { trades: '1', baseVolume: '0.05', quoteVolume: '100' }

test('固定视口不重复跨真机桥发送数千个时间戳，同端点之内的历史修正仍会更新', () => {
  const viewport = Object.create(ChartViewport.prototype),
    packets = []
  viewport.settings = { accountMarks: true }
  viewport.key = 1
  viewport.notify = (msg) => packets.push(msg)
  const rows = Array.from({ length: 8192 }, (_, i) => ({ timestamp: i * 60000, close: 1 }))
  viewport.reportAccountWindow(rows, 0, rows.length)
  for (let i = 0; i < 100; i++) {
    rows.at(-1).close++
    viewport.reportAccountWindow(rows, 0, rows.length)
  }
  assert.equal(packets.length, 1)
  rows[10] = { timestamp: rows[10].timestamp + 1000, close: 1 }
  viewport.reportAccountWindow(rows, 0, rows.length)
  assert.equal(packets[1].times[10], rows[10].timestamp)
  viewport.reportAccountWindow(rows, 1, rows.length)
  viewport.key = 2
  viewport.reportAccountWindow(rows, 1, rows.length)
  assert.equal(packets.length, 4)
  assert.equal(packets.at(-1).version, 2)
  viewport.settings.accountMarks = false
  viewport.clearAccountLayer()
  viewport.reportAccountWindow(rows, 2, rows.length)
  assert.equal(packets.length, 4)
})

test('平移时等待新范围，切账户后丢弃延迟回来的旧账户响应', { timeout: 5000 }, async (t) => {
  const f = chartSession(t, [0])
  const first = await f.request()
  first.reply('1', 'a', [{ time: 0, buy: flow }])
  await settled()
  assert.equal(f.marks.state.value, 'ready')
  f.marks.retry()
  const conditional = await f.request()
  assert.equal(conditional.query.known, 'a'.repeat(64))
  conditional.reply('1', 'a')
  await settled()
  f.times.value = [60000]
  assert.equal(f.marks.state.value, 'loading')
  const old = await f.request()
  f.context.value = null
  f.token.value = 'session-b'
  assert.deepEqual(f.marks.markers.value, [])
  f.context.value = {
    source: 'venue-spot',
    account: 'margin',
    owner: 'second',
    symbol: 'ETHUSDT',
    interval: '1m',
    version: 2
  }
  const next = await f.request()
  assert.equal(next.query.account, 'margin')
  assert.equal(next.query.known, undefined)
  next.reply('2', 'b', [{ time: 60000, sell: flow }])
  old.reply('3', 'c', [{ time: 60000, buy: flow }])
  await settled()
  assert.equal(f.marks.state.value, 'ready')
  assert.deepEqual(f.marks.markers.value, [{ time: 60000, sell: flow }])
  f.context.value = null
  assert.deepEqual(f.marks.markers.value, [])
  assert.equal(f.marks.state.value, 'idle')
})

test('超宽视图在不同账本版本显示分根成交，到同一版本后再给出区间合计', { timeout: 5000 }, async (t) => {
  const dates = Array.from({ length: 8194 }, (_, i) => i * 60000)
  const f = chartSession(t, dates)
  const early = { time: dates[0], buy: flow },
    late = { time: dates.at(-1), sell: flow }
  const first = await f.request()
  assert.equal(first.query.times.length, 8193)
  first.reply('1', 'a', [early])
  const last = await f.request()
  assert.deepEqual(last.query.times, dates.slice(-1))
  last.reply('2', 'b', [late])
  await settled()
  assert.equal(f.marks.state.value, 'partial')
  assert.deepEqual(f.marks.markers.value, [early, late])
  f.marks.retry()
  const refreshed = await f.request()
  assert.equal(refreshed.query.known, 'a'.repeat(64))
  refreshed.reply('2', 'c', [early])
  const current = await f.request()
  assert.equal(current.query.known, 'b'.repeat(64))
  current.reply('2', 'b')
  await settled()
  assert.equal(f.marks.state.value, 'ready')
  assert.equal(countAccountTrades(f.marks.markers.value), '2')
})
