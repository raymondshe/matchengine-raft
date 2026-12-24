import test from 'node:test'
import assert from 'node:assert/strict'
import { validOrigin, priceOriginLabel, referenceForFrame } from '../utils/orderTicket.js'
import {
  chartDate,
  chartZoneParam,
  chartZoneFromParam,
  explicitChartZone,
  preferredChartZone
} from '../utils/chart.js'
import {
  tradingJournal,
  tradeIntentKey,
  matchesTradingAck,
  checkTradingReceipt
} from '../utils/tradingRequests.js'
const b = {
  kind: 'order',
  venue: 'spot',
  wallet: 'spot',
  symbol: 'ETH',
  type: 'limit',
  side: 'buy',
  quantity: '0.01',
  price: '1801'
}
const n = 'same-device-original-request'
const posted = { id: 'one', state: 'open', filled: '0', remaining: '0.01' }
test('断线查回画线取价时核对原始工具、锚点、时间和限价，复盘使用锚点所在蜡烛', () => {
  const openTime=Date.UTC(2024,1,29,12), atMs=openTime+45000
  const origin={symbol:'ETHUSDT',source:'venue-spot',interval:'1m',field:'drawing',openTime,price:b.price,
    drawing:{tool:'priceChannelLine',point:2,atMs}}
  const body={...b,chartPrice:origin}, receipt={...posted,chartPrice:origin}
  assert.ok(validOrigin(origin,'ETH'));assert.match(priceOriginLabel(origin,'UTC'),/12:00:45.*价格通道 锚点 C/)
  assert.ok(matchesTradingAck(body,receipt,'owner'))
  assert.equal(matchesTradingAck(body,posted,'owner'),false)
  for (const change of [{tool:'parallelStraightLine'},{point:0},{atMs:atMs+1000}]) {
    assert.equal(matchesTradingAck(body,{...posted,chartPrice:{...origin,drawing:{...origin.drawing,...change}}},'owner'),false)
  }
  for (const change of [{tool:'segment'},{point:3},{atMs:atMs+60000}]) {
    assert.equal(validOrigin({...origin,drawing:{...origin.drawing,...change}},'ETH'),false)
  }
  const ref={...origin,source:'spot',eventKind:'drawing',eventTime:atMs}
  assert.equal(referenceForFrame(ref,'spot','1s').openTime,atMs)
  assert.equal(referenceForFrame(ref,'venue-spot','1s'),null)
})
function storage() {
  const values = new Map()
  return {
    get: (k) => structuredClone(values.get(k)),
    set: (k, v) => values.set(k, structuredClone(v)),
    remove: (k) => values.delete(k),
    values
  }
}
test('进程重启后找回原始委托及编号，交易服务器和账户各自隔离', () => {
  const s = storage(),
    j = tradingJournal('A', s)
  const e = j.reserve('owner', b, n, 'legacy-key', 'UTC')
  assert.equal(j.sending(e), true)
  assert.equal(j.sending(e), false)
  assert.deepEqual(j.visible('owner'), [])
  const reload = tradingJournal('A', s)
  assert.deepEqual(reload.visible('owner'), [e])
  assert.equal(reload.visible('owner')[0].zone, 'UTC')
  assert.equal(reload.reserve('owner', b, n, 'legacy-key', 'Asia/Shanghai').zone, 'UTC')
  assert.deepEqual(e.body, b)
  assert.deepEqual(reload.visible('other'), [])
  assert.deepEqual(tradingJournal('B', s).visible('owner'), [])
  const reordered = Object.fromEntries(Object.entries(b).reverse())
  assert.equal(tradeIntentKey(b), tradeIntentKey(reordered))
  assert.deepEqual(reload.reserve('owner', reordered, n, 'new-key'), e)
  assert.throws(() => reload.reserve('owner', b, 'new-number', 'different-key'))
  assert.throws(() => reload.reserve('owner', { ...b, quantity: '0.02' }, n, 'different-key'))
  assert.throws(() => reload.reserve('owner', { kind: 'login', password: 'sensitive' }, 'unused', 'x'))
  assert.throws(() => reload.reserve('owner', { ...b, followUp: { session: 'sensitive' } }, 'unused', 'x'))
  assert.ok(!JSON.stringify([...s.values]).includes('sensitive'))
  reload.backoff(e, 12345)
  assert.equal(reload.visible('owner')[0].retryAt, 12345)
  reload.complete(e)
  assert.equal(reload.visible('owner').length, 0)
})
test('只接受对应账户、原编号、完整数量和组合后续条款的回报', () => {
  const e = { owner: 'owner', nonce: n, body: b }
  const result = { owner: e.owner, operation: n, status: 'posted', item: posted }
  assert.equal(checkTradingReceipt(result, e), result)
  for (const wrong of [
    { owner: 'other' },
    { operation: 'other' },
    { status: 'unknown' },
    { status: 'missing' },
    { item: { ...posted, remaining: '0.02' } },
    { item: null }
  ]) {
    assert.throws(() => checkTradingReceipt({ ...result, ...wrong }, e))
  }
  for (const status of ['missing', 'abandoned'])
    assert.equal(checkTradingReceipt({ ...result, status, item: null }, e).status, status)
  assert.ok(matchesTradingAck({ kind: 'cancel_order', id: 'target' }, { ok: true }, 'owner'))
  assert.equal(matchesTradingAck({ kind: 'cancel_order' }, { ok: false }, 'owner'), false)
  const combo = { ...b, kind: 'spot_order_list' }
  assert.equal(matchesTradingAck(combo, posted, 'owner'), false)
  assert.equal(
    matchesTradingAck(combo, { ...posted, followUp: { id: 'one', owner: 'other' } }, 'owner'),
    false
  )
  assert.ok(matchesTradingAck(combo, { ...posted, followUp: { id: 'one', owner: 'owner' } }, 'owner'))
  assert.equal(
    matchesTradingAck(
      { ...b, timeInForce: 'GTD', goodTillDate: 456 },
      { ...posted, timeInForce: 'GTD', goodTillDate: 455 },
      'owner'
    ),
    false
  )
})

test('回看取价、成交和到期时只接收支持的图表时区，跨日秒仍对应同一根蜡烛', () => {
  const stamp = Date.parse('2024-02-29T23:59:59.987Z')
  const saved = { zone: 'Asia/Shanghai' }
  const original = explicitChartZone('UTC') || preferredChartZone(saved)
  assert.equal(chartDate(stamp, original, 'YYYY-MM-DD HH:mm:ss.SSS'), '2024-02-29 23:59:59.987')
  assert.equal(
    chartDate(stamp, preferredChartZone(saved), 'YYYY-MM-DD HH:mm:ss.SSS'),
    '2024-03-01 07:59:59.987'
  )
  for (const name of ['UTC', 'Asia/Shanghai']) {
    const param = chartZoneParam(name)
    assert.equal(encodeURIComponent(param), param)
    assert.equal(chartZoneFromParam(param), name)
  }
  assert.equal(chartZoneFromParam('Asia%2FShanghai'), 'Asia/Shanghai')
  for (const input of ['', 'GMT-8', ['UTC'], undefined]) assert.equal(explicitChartZone(input), undefined)
})
