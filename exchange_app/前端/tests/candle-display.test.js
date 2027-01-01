import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'
import { candleCountdown, exchangeClock } from '../utils/candleClock.js'
import { ChartViewport } from '../components/chart/viewport.js'

test('普通重绘和连续全屏调整落在同一帧时，先应用最后一次实际画布大小', () => {
  const source = readFileSync(new URL('../node_modules/.cache/exchange-chart-renderer.mjs', import.meta.url), 'utf8')
  const start = source.indexOf('    Canvas.prototype._executeListener =')
  const end = source.indexOf('    Canvas.prototype.update =', start)
  const frames = [], painted = []
  class Canvas {}
  runInNewContext(source.slice(start, end), {
    Canvas, DEFAULT_REQUEST_ID: -1, requestAnimationFrame: fn => frames.push(fn)
  })
  const canvas = Object.assign(new Canvas(), {
    _requestAnimationId: -1, _width: 300, _height: 188, _ctx: { clearRect() {} },
    _listener() { painted.push([this._width, this._height]) }
  })
  canvas._executeListener()
  canvas._executeListener(() => { canvas._height = 310 })
  canvas._executeListener(() => { canvas._width = 320; canvas._height = 446 })
  canvas._executeListener()
  assert.equal(frames.length, 1)
  frames.shift()()
  assert.deepEqual(painted, [[320, 446]])
  canvas._executeListener(() => { canvas._height = 188 })
  frames.shift()()
  assert.deepEqual(painted.at(-1), [320, 188])
})

test('收盘时刻使用实际周月边界，旧蜡烛与未来蜡烛不显示倒计时', () => {
  const feb = Date.UTC(2024, 1, 1), march = Date.UTC(2024, 2, 1)
  assert.equal(candleCountdown(feb, '1M', feb), '29天 00:00:00')
  assert.equal(candleCountdown(feb, '1M', march - 3600000), '01:00:00')
  assert.equal(candleCountdown(feb, '1M', march - 1), '00:01')
  assert.equal(candleCountdown(feb, '1M', march), '')
  const monday = Date.UTC(2024, 1, 26)
  assert.equal(candleCountdown(monday, '1w', march), '3天 00:00:00')
  assert.equal(candleCountdown(feb, '1m', feb + 10000), '00:50')
  assert.equal(candleCountdown(feb, '1s', feb + 1000), '')
  for (const args of [[feb,'1s',feb-1], [feb,'1h',null], [feb,'unknown',feb], [NaN,'1m',feb]]) {
    assert.equal(candleCountdown(...args),'')
  }
})

test('多个图共用一次校时，估计往返中点，设备时钟原点与交易所无关', async () => {
  let elapsed = 1700, reads = 0, reply
  const clock = exchangeClock(() => { reads++; return new Promise(resolve => { reply = resolve }) }, () => elapsed)
  const a = clock.sync(true), b = clock.sync(true)
  assert.equal(a, b)
  await Promise.resolve()
  elapsed += 200
  reply({serverTime: 1740000000000})
  await a
  assert.equal(clock.now(), 1740000000100)
  elapsed += 900
  await clock.sync()
  assert.equal(clock.now(), 1740000001000)
  assert.equal(reads, 1)
  elapsed += 60000
  assert.equal(clock.now(), null)
})

test('慢响应、旧后端和网络中断不产生时间，恢复后按服务器重新计时', async () => {
  let t = 0, delay = 2001, response = { serverTime: 123000 }, reads = 0
  const clock = exchangeClock(async () => {
    reads++; t += delay
    if (response === null) throw Error('offline')
    return response
  }, () => t)
  await clock.sync()
  assert.equal(clock.now(), null)
  await clock.sync()
  assert.equal(reads, 1)
  t += 5000; delay = 20; response = { time: 123 }
  await clock.sync()
  assert.equal(clock.now(), null)
  t += 5000; response = null
  await clock.sync()
  assert.equal(clock.now(), null)
  t = 100; response = {serverTime: 456000}
  await clock.sync()
  assert.equal(clock.now(), 456010)
})

test('缩小后按真实蜡烛间距切换，过渡宽度内保持图形并恢复用户原选项', () => {
  let space = 7
  const changes = []
  const view = Object.create(ChartViewport.prototype)
  view.settings = { type: 'ohlc', zoomToArea: true }
  view.chart = { getBarSpace: () => space, setStyles: s => changes.push(s.candle) }
  for (const n of [7, 3.2, 3, 3.4, 3.95, 4]) { space = n; view.applyChartType() }
  assert.deepEqual(changes.map(s=>s.type), ['ohlc','area','ohlc'])
  space = 1
  view.applyChartType()
  view.settings.zoomToArea = false
  view.applyChartType()
  assert.equal(changes.at(-1).type, 'ohlc')
  view.settings.zoomToArea = true
  view.settings.type = 'line'
  view.applyChartType()
  assert.equal(changes.at(-1).area.backgroundColor, 'transparent')
  assert.equal(view.autoArea, false)
  view.settings.type = 'area'
  view.applyChartType()
  assert.ok(Array.isArray(changes.at(-1).area.backgroundColor))
  assert.equal(view.autoArea, false)
})

test('正反向与左右价格轴的倒计时跟随最新价，靠底时移到标签上方', () => {
  const view = Object.create(ChartViewport.prototype)
  view.settings = {countdown:true,axis:'right'}
  let box = {left:285,right:340,top:25,height:180}, y = 20
  view.el = {getBoundingClientRect:()=>({left:10,right:340,top:15})}
  view.chart = {
    getDom:()=>({getBoundingClientRect:()=>box}),
    convertToPixel:()=>({y}),
    getStyles:()=>({candle:{priceMark:{last:{text:{size:10,paddingTop:2,paddingBottom:2}}}}})
  }
  assert.deepEqual(view.countdownAnchor({close:123}), {top:38,right:0})
  view.settings.axis='left'; box={...box,left:10,right:65}; y=200
  assert.deepEqual(view.countdownAnchor({close:123}), {top:160,left:0})
  view.settings.countdown=false
  assert.equal(view.countdownAnchor({close:123}),null)
})

test('切换全屏后十字线按所选分钟重算位置，新手势和已切换的行情不会被旧回调覆盖', t => {
  const frames = new Map()
  let id = 0
  const before = [globalThis.requestAnimationFrame, globalThis.cancelAnimationFrame]
  globalThis.requestAnimationFrame = f => { frames.set(++id, f); return id }
  globalThis.cancelAnimationFrame = key => frames.delete(key)
  t.after(() => {
    for (const [i, k] of ['requestAnimationFrame','cancelAnimationFrame'].entries()) {
      if (before[i]) globalThis[k] = before[i]
      else delete globalThis[k]
    }
  })
  const flush = () => {
    while (frames.size) {
      const [key, run] = frames.entries().next().value
      frames.delete(key)
      run()
    }
  }
  const at = Date.UTC(2024,10,3,6,30)
  const row = [at,68478.96,68480,68460.63,68479.99,3.74876]
  const chart = Object.create(ChartViewport.prototype)
  chart.data = { view:{ kind:'point',time:at,pointPercent:75 }, frame:'1m', rows:[row] }
  chart.settings = { scale: 'normal' }
  chart.activity = chart.initialActivity = 0
  let width = 390
  const drawn = []
  chart.chart = {
    convertToPixel: ({timestamp}) => { assert.equal(timestamp,at); return {x:width*.75,y:100} },
    convertFromPixel: ([a,b]) => [a,b].map(p=>({value:68480-(p.y-100)*.5})),
    getSize: () => ({width}),
    executeAction: (name,p) => {
      assert.equal(name,'onCrosshairChange')
      assert.equal(68480-(p.y-100)*.5,row[4])
      drawn.push(p.x)
    }
  }
  chart.restorePointCursor(null)
  width = 360
  flush()
  assert.deepEqual(drawn,[270])
  chart.restorePointCursor(row)
  chart.activity++
  flush()
  chart.restorePointCursor(row)
  chart.data = { ...chart.data }
  flush()
  assert.deepEqual(drawn,[270])
})
