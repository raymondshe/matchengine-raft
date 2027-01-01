import test from 'node:test'
import assert from 'node:assert/strict'
import {
  candlePrices,
  priceAtTick,
  makeOrderTicket,
  validOrderRecord,
  validOrigin,
  priceOriginLabel
} from '../utils/orderTicket.js'
import { normalizeDeadline, deadlineLabel, expiryReference, referenceForFrame } from '../utils/orderTicket.js'

const openTime = Date.UTC(2024, 1, 29, 8),
  origin = {
    symbol: 'ETHUSDT',
    source: 'venue-spot',
    interval: '15m',
    openTime,
    field: 'high',
    price: '2003'
  }
const entry = {
  symbol: 'ETH',
  venue: 'spot',
  wallet: 'spot',
  side: 'buy',
  type: 'limit',
  policy: 'GTC',
  price: '2003.00',
  quantity: '.05',
  leverage: 1
}
test('GTD 按服务器时间截断到秒，跨北京和 UTC 日期保持同一个截止点', () => {
  const serverNow=Date.UTC(2026,10,21,15,50,0,300), end=Date.UTC(2026,10,21,16,1)
  assert.equal(normalizeDeadline(end+997,serverNow),end)
  assert.match(deadlineLabel(end),/2026-11-22 00:01:00 北京时间/)
  for (const bad of [serverNow+600000,'1795305028000',NaN,253402300799000,null])
    assert.throws(()=>normalizeDeadline(bad,serverNow))
  assert.equal(makeOrderTicket({...entry,venue:'perp',wallet:'futures',policy:'GTD',goodTillDate:end+888,serverNow}).goodTillDate,end)
  assert.equal(makeOrderTicket({...entry,policy:'GTD',goodTillDate:end,serverNow}).goodTillDate,end)
  assert.equal(makeOrderTicket({...entry,type:'market',policy:'GTD'}).goodTillDate,undefined)
})
test('到期 K 线按原截止时刻定位，释放的余量和委托价可回查', () => {
  const created=1700000000,end=(created+1200)*1000
  const d={id:'order',seq:'1',revision:'0',venue:'perp',wallet:'futures',symbol:'BTC',side:'buy',type:'limit',intent:'open',
    timeInForce:'GTD',state:'expired',price:'60000',quantity:'0.006',filled:'0.002',remaining:'0.004',reserve:'0',created,
    goodTillDate:end,expiry:{atMs:end+1450,quantity:'0.004',released:'48'}}
  assert.equal(validOrderRecord(d),true)
  const point=expiryReference(d)
  assert.equal(point.eventTime,end);assert.equal(point.windowStart,created*1000);assert.equal(point.price,'60000')
  assert.equal(referenceForFrame(point,'venue-perp','1h').openTime,Math.floor(end/3600000)*3600000)
  assert.equal(expiryReference({...d,state:'cancelled',expiry:undefined}),null)
  for (const change of [{goodTillDate:end+.1},{expiry:{...d.expiry,atMs:end-1}},{expiry:{...d.expiry,quantity:'0.003'}},
    {expiry:undefined},{venue:'spot',wallet:'spot'},{timeInForce:'GTC'}]) assert.equal(validOrderRecord({...d,...change}),false)
})
test('从蜡烛开高低收和坐标取限价，携带市场和原始开盘时刻', () => {
  assert.deepEqual(
    candlePrices([openTime, '2000.005', '2003', '1999.999', '2001.234', '0']).map((q) => q.price),
    ['2000.01', '2003', '2000', '2001.23']
  )
  assert.equal(priceAtTick(0.005), '0.01')
  for (const p of [true, [], null, '', 0.004, NaN, Infinity, 1000000000.01]) assert.equal(priceAtTick(p), '')
  assert.ok(validOrigin(origin, 'ETH'))
  assert.match(priceOriginLabel(origin, 'UTC'), /2024-02-29 08:00:00 UTC · 最高/)
  assert.match(priceOriginLabel(origin, 'Asia/Shanghai'), /16:00:00 北京时间/)
  for (const d of [
    { symbol: 'BTCUSDT' },
    { source: 'unknown' }, { source: '__proto__' },
    { field: 'best' },
    { interval: '1q' },
    { openTime: openTime + 0.1 },
    { price: '0.001' }
  ])
    assert.equal(validOrigin({ ...origin, ...d }, 'ETH'), false)
})
test('现货只挂单与合约 GTX 编码正确，市价沿用保护价，手改价格后移除旧取价来源', () => {
  const body = makeOrderTicket({ ...entry, origin, policy: 'POST_ONLY' })
  assert.equal(body.type, 'limit_maker')
  assert.equal(body.timeInForce, undefined)
  assert.equal(body.price, '2003')
  assert.equal(body.quantity, '0.05')
  assert.deepEqual(body.chartPrice, origin)
  assert.notEqual(body.chartPrice, origin)
  const perp = makeOrderTicket({
    ...entry,
    venue: 'perp',
    wallet: 'futures',
    policy: 'POST_ONLY',
    contract: 'long',
    quantity: '.0001'
  })
  assert.equal(perp.timeInForce, 'GTX')
  assert.equal(perp.intent, 'close')
  for (const policy of ['GTC', 'IOC', 'FOK'])
    assert.equal(makeOrderTicket({ ...entry, policy }).timeInForce, policy)
  assert.equal(makeOrderTicket({ ...entry, type: 'market', policy: 'FOK' }).timeInForce, undefined)
  assert.equal(makeOrderTicket({ ...entry, price: '2004', origin }).chartPrice, undefined)
  assert.equal(makeOrderTicket({ ...entry, wallet: 'margin:ETH' }).wallet, 'margin')
  for (const change of [
    { quantity: '.0001' },
    { quantity: '1e-2' },
    { price: '1990.004' },
    { price: '0' },
    { policy: 'gtx' }, { policy: 'toString' }
  ])
    assert.throws(() => makeOrderTicket({ ...entry, ...change }))
})
test('委托回报校验实际成交、剩余量和解冻量，较大序号保留精度', () => {
  const r = {
    id: 'test',
    seq: '9007199254740993',
    revision: '0',
    venue: 'spot',
    wallet: 'spot',
    symbol: 'ETH',
    side: 'buy',
    type: 'limit',
    intent: 'open',
    state: 'expired',
    timeInForce: 'IOC',
    created: 1700000000,
    price: '2003',
    quantity: '0.05',
    filled: '0.04',
    remaining: '0.01',
    reserve: '0',
    chartPrice: origin
  }
  assert.ok(validOrderRecord(r))
  for (const d of [
    { seq: 100 },
    { reserve: '20.03' },
    { filled: '0.041' },
    { wallet: 'futures' },
    { chartPrice: { ...origin, symbol: 'BTCUSDT' } }
  ])
    assert.equal(validOrderRecord({ ...r, ...d }), false)
})

test('复盘价格线使用已确认的限价和原蜡烛，遇到缺档或移出视窗就收起', async () => {
  const { OrderReference, referencePoint } = await import('../components/chart/orderReference.js')
  const rows = [{ timestamp: openTime - 60000, close: 1980 }, { timestamp: openTime, close: 2000 }]
  assert.deepEqual(referencePoint(rows, openTime, '2003'), { dataIndex: 1, value: 2003 })
  assert.equal(referencePoint(rows, openTime - 30000, '2003'), null)
  const line = Object.create(OrderReference.prototype)
  Object.assign(line, { reference: origin, line: { style: {} }, dot: { style: {} }, label: { style: {} },
    chart: { convertToPixel: p => ({ x: p.dataIndex * 20, y: 2010 - p.value }), getSize: () => ({ width: 100, height: 80 }) } })
  line.draw(rows, { from: 0, to: 2 })
  assert.equal(line.line.style.top, '7px')
  assert.equal(line.dot.style.left, '20px')
  line.draw(rows, { from: 0, to: 1 })
  assert.equal(line.line.style.display, 'none')
})
