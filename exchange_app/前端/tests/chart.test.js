import test from 'node:test'
import assert from 'node:assert/strict'
import { ChartViewport, priceGridTicks, visibleIndicatorLegend } from '../components/chart/viewport.js'
import { chartPct } from '../utils/format.js'

import { parseStudy, savedStudies, studies, studyLookback, wilderRsi } from '../utils/studies.js'
import {
  readTradeActivity,
  rangeTradeActivity,
  formatTradeAmount,
  tradeAverage,
  candleMovement,
  aggressorSplit
} from '../utils/tradeActivity.js'
import {
  DAY,
  candleIndexAt,
  decimalPlaces,
  candlePriceDigits,
  archivedBars,
  adjacentRange,
  calendarRange,
  lookbackRange,
  rangeDateLabel,
  rangeRuler,
  readRuler,
  elapsedLabel,
  chartSnapshot,
  candleForReadout,
  bucketStart,
  chartDate,
  clockColumns,
  clockIndices,
  clockSelection,
  customRange,
  dateInput,
  marketTimestamp,
  duration,
  firstVisibleBar,
  fixedRange,
  fitsView,
  initialQuery,
  nextBucket,
  normalizeBars,
  periods,
  parseChartPercent,
  timeZoomFactor,
  presetRange,
  presets,
  rangePeriod,
  timeForFrameChange,
  viewForSourceChange
} from '../utils/chart.js'

const drawnRange = (a, start, b, end) => ({
  name: rangeRuler, id: 'ruler', points: [{ timestamp: a, value: start }, { timestamp: b, value: end }]
})

test('横向缩放的步幅以蜡烛间距为基准，放大再缩小可以回到原宽度', () => {
  for (const step of [1,10,25,37,50,100]) {
    const bigger=timeZoomFactor(String(step),true), smaller=timeZoomFactor(step,false)
    assert.equal(bigger,1+step/100)
    assert.ok(Math.abs(12*bigger*smaller-12)<1e-12)
  }
  for (const step of [undefined,0,-1,101,'1.5','abc']) assert.equal(timeZoomFactor(step,true),null)
})

test('指定起点向后跨越闰日，翻页保持时长和选定周期', () => {
  for (const zone of ['UTC','Asia/Shanghai']) {
    const start=dateInput('2024-02-29',zone,'23:00:00'), now=start+3*DAY
    const range=fixedRange(lookbackRange('90','minute',start,zone,now,true,true),'1m')
    assert.equal(range.start,start)
    assert.equal(range.end+1,dateInput('2024-03-01',zone,'00:30:00'))
    const next=adjacentRange(range,1,zone,now)
    assert.equal(next.start,range.end+1)
    assert.deepEqual(next.step.lookback,{count:90,unit:'minute',forward:true})
    assert.equal(adjacentRange(next,-1,zone,now).start,start)
    assert.equal(lookbackRange(1,'second',now-1000,zone,now,false,true).frame,'1m')
    assert.throws(()=>lookbackRange(2,'second',now-1000,zone,now,true,true),/超出当前/)
  }
})

test('回看任意时长以截止时刻为右开边界，相邻窗口连续并保留时长和所选周期', () => {
  for (const zone of ['UTC', 'Asia/Shanghai']) {
    const until = dateInput('2024-03-01', zone, '00:30:00'), now = until + DAY
    const selected = fixedRange(lookbackRange('90', 'minute', until, zone, now), '1m')
    assert.equal(selected.start, dateInput('2024-02-29', zone, '23:00:00'))
    assert.equal(selected.end + 1, until)
    const previous = adjacentRange(selected, -1, zone, now)
    assert.equal(previous.end + 1, selected.start)
    assert.deepEqual(adjacentRange(previous, 1, zone, now), selected)
    const clipped = adjacentRange(selected, 1, zone, until + 1000)
    assert.equal(clipped.end, until + 1000)
    assert.deepEqual(adjacentRange(clipped, -1, zone, until + 1000), selected)
    assert.equal(selected.label.includes('23:00:00'), true)
  }
})

test('秒至周的回看校验历史起点、当前时间、行情源和固定周期容量', () => {
  const now = Date.UTC(2026, 10, 20, 8)
  for (const [unit, ms] of [['second', 1000], ['minute', 60000], ['hour', 3600000], ['day', DAY], ['week', 7*DAY]]) {
    const result = lookbackRange(3, unit, now, 'UTC', now)
    assert.equal(result.end - result.start + 1, 3*ms)
  }
  assert.equal(lookbackRange(45, 'second', now, 'UTC', now, false).frame, '1m')
  for (const count of [0, '3.5', '-2', '1e3', ' ', Number.MAX_SAFE_INTEGER]) {
    assert.throws(() => lookbackRange(count, 'minute', now, 'UTC', now))
  }
  assert.throws(() => lookbackRange(1, 'month', now, 'UTC', now))
  assert.throws(() => lookbackRange(2, 'day', dateInput('2009-01-02','UTC'), 'UTC', now))
  assert.throws(() => lookbackRange(1, 'hour', now+1, 'UTC', now))
  assert.throws(() => fixedRange(lookbackRange(6, 'day', now, 'UTC', now), '1m'), /8192/)
})

test('左右价格轴为完整的最新价和百分比标签保留空间', () => {
  for (const axis of ['left', 'right']) {
    let width = 36, margin = 4, measured = ''
    const context = {
      save() {}, restore() {},
      measureText(label) { measured = label; return { width: label.length * 6 } }
    }
    const view = Object.create(ChartViewport.prototype)
    view.priceDigits = 2
    view.settings = { scale: 'log', axis }
    view.chart = {
      getSize: () => ({ width }),
      getDom: () => ({ querySelector: () => ({ getContext: () => context }) }),
      getStyles: () => ({
        candle: { priceMark: { last: { text: { size: 10, weight: 'normal', family: 'Arial', paddingLeft: 4, paddingRight: 4 } } } },
        yAxis: { tickText: { marginEnd: margin } }
      }),
      setStyles({ yAxis }) {
        width += yAxis.tickText.marginEnd - margin
        margin = yAxis.tickText.marginEnd
      }
    }
    const check = (a, b) => view.fitLastPriceLabel({ close: a }, { close: b })
    check(1910, 2000)
    assert.equal(measured, '2,000.00')
    assert.equal(width, 57)
    check(1910, 2000)
    assert.equal(width, 57)
    view.settings.scale = 'percentage'
    check(4, 1000)
    assert.equal(measured, '24,900.00%')
    assert.equal(width, 69)
  }
})

test('量尺按点选方向计算价差、涨跌幅，跳过无成交的周期', () => {
  const times = [0, 1000, 8000]
  const rows = times.map(timestamp => ({ timestamp }))
  const forward = readRuler(drawnRange(0, 80, 8000, 100), rows, '1s', 2)
  assert.deepEqual([forward.difference, forward.percent, forward.elapsed, forward.bars], [20, 25, 8000, 2])
  const backward = readRuler(drawnRange(8000, 100, 0, 80), rows, '1s', 2)
  assert.deepEqual([backward.difference, backward.percent, backward.elapsed, backward.bars], [-20, -20, 8000, 2])
  assert.equal(elapsedLabel(backward.elapsed), '8秒')
  assert.equal(elapsedLabel(90061000), '1天 1小时 1分 1秒')
})

test('量尺切换月线和日线时按真实日历定位，两端在同一根时相隔零根', () => {
  const feb = Date.UTC(2024, 1, 1), mar = Date.UTC(2024, 2, 1), leap = mar - DAY
  const months = [{ timestamp: feb }, { timestamp: mar }]
  const r = drawnRange(leap, .00000114, mar, .00000124)
  const monthly = readRuler(r, months, '1M', 8)
  assert.equal(monthly.bars, 1)
  assert.equal(monthly.difference, .0000001)
  assert.equal(readRuler(drawnRange(feb, 10, leap, 10), months, '1M', 2).bars, 0)
  assert.equal(readRuler(r, [{ timestamp: mar }], '1d', 8).bars, null)
  assert.equal(elapsedLabel(0), '0秒')
})

test('量尺在数据缺口保留时间与价差，零基准和缺失端点分别处理', () => {
  const r = drawnRange(0, 0, 5000, 1.0051)
  assert.equal(readRuler(null, [], '1s', 2), null)
  assert.equal(readRuler({ name: rangeRuler, points: [] }, [], '1s', 2), null)
  const measured = readRuler(r, [{ timestamp: 0 }, { timestamp: 10000 }], '1s', 2)
  assert.deepEqual([measured.bars, measured.percent, measured.difference, measured.elapsed], [null, null, 1.01, 5000])
})

test('量尺在新周期和重新打开时保留首次取点的报价精度', () => {
  const r = { ...drawnRange(0, 1.2345, 1000, 1.2467), extendData: { digits: 4 } }
  const saved = readRuler(r, [], '1M', 2)
  assert.deepEqual([saved.digits, saved.start, saved.end, saved.difference], [4, 1.2345, 1.2467, .0122])
  r.extendData.digits = 100
  assert.equal(readRuler(r, [], '1s', 3).digits, 3)
})

const time = Date.UTC(2024, 1, 1)
test('秒级时间滚轮保留手输值、确认的秒和跨日区间，只接受有效时分秒', () => {
  assert.deepEqual(clockColumns.map(c => c.length), [24, 60, 60])
  for (const value of ['00:00:00', '12:34:17', '23:59:59']) {
    assert.equal(clockSelection(clockIndices(value)), value)
  }
  assert.deepEqual(clockIndices('08:09'), [8, 9, 0])
  assert.deepEqual(clockIndices('24:00:00'), [0, 0, 0])
  assert.equal(clockSelection(['0', '3', '7']), '00:03:07')
  for (const bad of [[24,0,0], [10,60,0], [10,0,60], [-1,0,0], [0,0], [null,0,0], ['','',0]])
    assert.equal(clockSelection(bad), null)
  const range = customRange({ fromDay:'2024-02-29', toDay:'2024-03-01', fromClock:clockSelection([23,59,57]),
    toClock:clockSelection([0,0,2]), zone:'Asia/Shanghai', now:Date.UTC(2024,2,2) })
  assert.equal(range.end - range.start + 1, 6000)
  assert.equal(range.frame, '1s')
})
test('成交额、笔数、主动买卖和区间均价按真实金额计算并保留超大整数精度', () => {
  const one = readTradeActivity(
    {
      trades: '9007199254740993',
      quoteVolume: '100.00000001',
      takerBuyVolume: '0.2',
      takerBuyQuoteVolume: '20.00000001'
    },
    '1'
  )
  const two = readTradeActivity(
    {
      trades: '2',
      quoteVolume: '65.00000009',
      takerBuyVolume: '0.3',
      takerBuyQuoteVolume: '40.00000001'
    },
    '0.5'
  )
  const range = rangeTradeActivity([{ activity: one }, { activity: two }], 0, 2)
  assert.deepEqual(range, {
    baseVolume: '1.5',
    quoteVolume: '165.0000001',
    trades: '9007199254740995',
    takerBuyVolume: '0.5',
    takerBuyQuoteVolume: '60.00000002'
  })
  assert.equal(formatTradeAmount(range.trades), '9,007,199,254,740,995')
  assert.equal(tradeAverage(range, 8), '110.00000007')
  assert.deepEqual(aggressorSplit(range, false), {
    buy: '0.5',
    sell: '1',
    buyPercent: '33.33',
    sellPercent: '66.67'
  })
  assert.deepEqual(aggressorSplit(range, true), {
    buy: '60.00000002',
    sell: '105.00000008',
    buyPercent: '36.36',
    sellPercent: '63.64'
  })
})
test('快照保留已知成交数据，缺字段、缺方向、无成交和超额主动量分别处理', () => {
  const input = [[time, '1', '2', '1', '1.5', '9007199254740993.12345678']]
  const activity = {
    trades: '1',
    quoteVolume: '123.45',
    takerBuyVolume: '9007199254740993.12345678',
    takerBuyQuoteVolume: '123.45'
  }
  const row = normalizeBars(input, { [time]: activity })[0]
  assert.equal(row[6].baseVolume, '9007199254740993.12345678')
  assert.deepEqual(normalizeBars([row])[0], row)
  assert.equal(normalizeBars(input, {})[0].length, 6)
  const unknown = readTradeActivity(
    { ...activity, takerBuyQuoteVolume: '123.45000000000001' },
    input[0][5]
  )
  assert.equal(aggressorSplit(unknown, true), null)
  assert.equal(
    rangeTradeActivity([{ activity: row[6] }, { activity: unknown }], 0, 2).takerBuyVolume,
    undefined
  )
  assert.equal(rangeTradeActivity([{ activity: row[6] }, {}], 0, 2), null)
  assert.equal(readTradeActivity({ ...activity, trades: '0' }, '1'), null)
  assert.equal(readTradeActivity({ ...activity, quoteVolume: 'Infinity' }, '1'), null)
  const zero = readTradeActivity(
    { trades: '0', quoteVolume: '0', takerBuyVolume: '0', takerBuyQuoteVolume: '0' },
    '0'
  )
  assert.equal(tradeAverage(zero, 2), '—')
  assert.equal(aggressorSplit(zero, false).buyPercent, null)
})
test('选中尚未收盘的蜡烛时，同周期新成交会同步更新选中明细', () => {
  const chart = Object.create(ChartViewport.prototype)
  chart.key = 7
  chart.pendingFocus = [time, 1, 2, 1, 1.5, 1]
  chart.chart = { getDataList: () => [{ timestamp: time }], updateData: () => {} }
  chart.reportSoon = () => {}
  let focused
  chart.focus = (r) => {
    focused = r
  }
  const activity = readTradeActivity({ trades: '2', quoteVolume: '2.5' }, '2')
  chart.update({
    version: 7,
    rows: [
      [time, 1, 2, 1, 1.5, 2, activity],
      [time + 60000, 1, 2, 1, 2, 1]
    ]
  })
  assert.equal(focused.timestamp, time)
  assert.equal(focused.activity.trades, '2')
})
test('设置每屏根数后价格轴变宽仍保持密度，手动缩放后沿用新的间距', async () => {
  const viewport = Object.create(ChartViewport.prototype)
  let width = 312, spacing = 6
  viewport.chart = {
    getSize: () => ({ width }),
    getDataList: () => [],
    getBarSpace: () => spacing,
    zoomAtCoordinate: (factor) => { spacing *= factor }
  }
  viewport.activity = 0
  viewport.settings = { anchor: 'center' }
  viewport.visibleWindow = () => ({ from: 0, to: 0 })
  const report = () => new Promise(resolve => {
    viewport.notify = resolve
    viewport.reportSoon()
  })
  viewport.command({ id: 1, type: 'barCount', count: 60 })
  assert.equal(spacing, 312 / 60)
  width = 290
  assert.equal((await report()).barCapacity, 60)
  assert.ok(Math.abs(spacing - 290 / 60) < 0.000001)
  viewport.command({ id: 2, type: 'zoom', factor: 2 })
  const manualSpacing = spacing
  width = 320
  assert.equal((await report()).barCapacity, Math.round(320 / manualSpacing))
  assert.equal(spacing, manualSpacing)
})
test('副图扩宽价格轴后用时间戳重新贴合已选区间，之前补入的历史不影响定位', () => {
  const v = Object.create(ChartViewport.prototype)
  const anchor = [],
    spacing = []
  const data = {
    rows: [[time - 60000], [time], [time + 60000]],
    frame: '1m',
    view: { kind: 'range', start: time, end: time + 119999 }
  }
  v.chart = {
    getSize: () => ({ width: 94 }),
    setLeftMinVisibleBarCount: () => {},
    setBarSpace: (n) => spacing.push(n),
    getBarSpace: () => 47,
    scrollToTimestamp: (t) => anchor.push(t)
  }
  v.fit(data, false)
  assert.deepEqual(anchor, [time + 60000])
  assert.deepEqual(spacing, [47])
  assert.equal(v.fittedWidth, 94)
})
test('日期范围首屏剔除落入边缘像素的预热蜡烛，手动平移或超宽区间照常浏览', () => {
  const v = Object.create(ChartViewport.prototype)
  const rows = Array.from({ length: 185 }, (_, i) => [time + i * DAY])
  const candles = rows.map(([timestamp]) => ({ timestamp }))
  const view = { kind: 'range', start: rows[1][0], end: rows[184][0] + DAY - 1 }
  const seed = { version: 7, rows, frame: '1d', view }
  let width = 340, space, from = 0
  v.key = seed.version
  v.activity = 1
  v.chart = {
    getSize: () => ({ width }),
    setLeftMinVisibleBarCount() {},
    setBarSpace(n) { space = n },
    getBarSpace: () => space,
    scrollToTimestamp() {},
    scrollByDistance(px) { from -= Math.round(px / space) }
  }
  v.visibleWindow = () => ({ from, to: rows.length })
  v.fit(seed, false)
  assert.deepEqual(v.alignRangeEdge(candles, v.visibleWindow()), { from: 1, to: 185 })
  v.activity++
  from = 0
  assert.deepEqual(v.alignRangeEdge(candles, v.visibleWindow()), { from: 0, to: 185 })
  width = 80
  v.fit(seed, false)
  assert.equal(v.rangeEdge, null)
})
test('历史指标跟随选中或最后可见的蜡烛，预载到右侧的数据不能替换读数', () => {
  const args = {
    kLineDataList: [1, 2, 3, 4].map((i) => ({ timestamp: time + i * 60000 })),
    indicator: {
      figures: [{ key: 'ma1', title: 'MA5: ', type: 'line' }],
      result: [{ ma1: 1 }, { ma1: 2 }, { ma1: 3 }, { ma1: 4 }]
    },
    crosshair: { dataIndex: 3 },
    bounding: { width: 90 },
    xAxis: { convertFromPixel: (x) => (x < 10 ? 0 : 2) },
    defaultStyles: { lines: [{ color: 'gold' }], bars: [{ noChangeColor: 'gray' }] }
  }
  assert.equal(visibleIndicatorLegend(args, null, '1m').values[0].value.text, 3)
  assert.equal(visibleIndicatorLegend(args, time + 120100, '1m').values[0].value.text, 2)
  assert.deepEqual(
    visibleIndicatorLegend({ ...args, crosshair: { paneId: 'candle_pane', dataIndex: 1 } }, null, '1m'),
    {}
  )
})
test('十一种指标保留独立参数，旧配置逐项校验，倍数可以带小数', () => {
  const prefs = savedStudies({ MA: [5, 20, 200], BOLL: [30, 2.25], MACD: [24, 12, 9], VOL: '5,10' })
  assert.equal(Object.keys(prefs).length, 11)
  for (const [id, spec] of Object.entries(studies))
    assert.deepEqual(parseStudy(id, spec.defaults), spec.defaults)
  assert.deepEqual(prefs.MA, [5, 20, 200])
  assert.deepEqual(prefs.BOLL, [30, 2.25])
  assert.deepEqual(prefs.MACD, [12, 26, 9])
  assert.deepEqual(prefs.VOL, [5, 10])
  for (const bad of [
    ['', 20, 99],
    [7, 25, 251],
    [7, 7, 99],
    [7, 6.2, 99],
    [1, 3, '2e2']
  ])
    assert.throws(() => parseStudy('MA', bad))
  assert.throws(() => parseStudy('MACD', [26, 12, 9]))
  assert.throws(() => parseStudy('BOLL', [20, 0.01]))
  assert.throws(() => parseStudy('BOLL', [20, 2.259]))
  assert.deepEqual(parseStudy('BOLL', ['20', '2.25']), [20, 2.25])
  assert.equal(studyLookback('BOLL', [10, 2]), 9)
  assert.equal(studyLookback('MACD', [7, 26, 9]), 33)
  assert.equal(studyLookback('DMI', [250, 250]), 747)
})
test('Wilder RSI 用足真实收盘差，覆盖连续上涨、下跌、平盘和递推', () => {
  const rsi = (prices) =>
    wilderRsi(
      prices.map((close) => ({ close })),
      { calcParams: [3], figures: [{ key: 'r' }] }
    ).map((x) => x.r)
  assert.deepEqual(rsi([1, 2, 3, 4]), [undefined, undefined, undefined, 100])
  assert.deepEqual(rsi([4, 3, 2, 1]), [undefined, undefined, undefined, 0])
  assert.deepEqual(rsi([2, 2, 2, 2, 2]), [undefined, undefined, undefined, 50, 50])
  const mixed = rsi([10, 12, 11, 14, 13])
  assert.ok(Math.abs(mixed[3] - (100 * 5) / 6) < 1e-10)
  assert.ok(Math.abs(mixed[4] - (100 * 10) / 15) < 1e-10)
})
test('修改同一指标的周期会在原图层重算，其余图层不重建', () => {
  const v = Object.create(ChartViewport.prototype)
  let made = [],
    updated = []
  const params = savedStudies()
  v.settings = { main: 'MA', sub: 'RSI', volume: true, parameters: params }
  v.panes = {}
  v.chart = {
    createIndicator(s, _, pane) {
      made.push(s)
      return pane.id
    },
    overrideIndicator(s, pane) {
      updated.push([s, pane])
    }
  }
  v.reportSoon = () => {}
  v.configure(v.settings)
  assert.deepEqual(
    made.map((x) => x.name),
    ['MA', 'VOL', 'RSI']
  )
  assert.equal(made[2].calc, wilderRsi)
  v.configure({ ...v.settings, parameters: { ...params, MA: [5, 20, 200] } })
  assert.equal(made.length, 3)
  assert.deepEqual(updated, [[{ name: 'MA', calcParams: [5, 20, 200] }, 'candle_pane']])
  assert.equal(v.lookback, 199)
})
test('长周期补足较早成交，与同方向拖动分页共用请求，到首笔即停', () => {
  const v = Object.create(ChartViewport.prototype)
  const rows = [{ timestamp: 2000 }],
    events = [],
    received = []
  v.key = 3
  v.data = { remote: true, rows: [[2000]], view: { kind: 'range' } }
  v.lookback = 199
  v.notify = (e) => events.push(e)
  v.reportSoon = () => {}
  v.warmIndicators(rows, 220)
  assert.equal(events.length, 0)
  v.warmIndicators(rows, 80)
  v.warmIndicators(rows, 60)
  v.need({ type: 'forward', data: rows[0], callback: (bars, more) => received.push([bars, more]) })
  assert.equal(events.length, 1)
  v.addPage({ ...events[0], rows: [[1000, 3, 4, 1, 2, 7]], more: false })
  assert.equal(received[0][0][0].timestamp, 1000)
  assert.equal(received[0][1], false)
  v.warmIndicators([{ timestamp: 1000 }], 2)
  assert.equal(events.length, 1)
})
test('屏幕日期只取绘图区内的蜡烛，并夹住头尾留白', () => {
  const rows = Array(320)
  const chart = {
    getDataList: () => rows,
    getSize: () => ({ width: 317 }),
    convertFromPixel: ([{ x: left }, { x: right }]) => {
      assert.ok(left > 0 && right < 317)
      return [{ dataIndex: 245 }, { dataIndex: 285 }]
    }
  }
  const range = () => ChartViewport.prototype.visibleWindow.call({ chart })
  assert.deepEqual(range(), { from: 245, to: 286 })
  chart.convertFromPixel = () => [{ dataIndex: -2 }, { dataIndex: 323 }]
  assert.deepEqual(range(), { from: 0, to: 320 })
  chart.getSize = () => ({ width: 0 })
  assert.deepEqual(range(), { from: 0, to: 0 })
})
const row = (t, open = 10, high = 12, low = 9, close = 11, vol = 2) => [t, open, high, low, close, vol]
test('行情去重排序，异常 OHLC 和缺失成交量不能进入图表', () => {
  const input = [
    row(time + 1),
    row(time, 8, 10, 6, 7),
    row(time, 10, 13, 9, 11),
    row(time + 2, 11, 10),
    row(time + 3, 10, 12, 9, 11, null)
  ]
  assert.deepEqual(normalizeBars(input), [row(time, 10, 13, 9, 11), row(time + 1)])
})
test('历史快照只合成有真实连续子周期的 OHLCV', () => {
  const h = duration['1h']
  const history = {
    '1h': [
      row(time - h),
      row(time, 10, 15, 9, 12, 2),
      row(time + h, 12, 16, 11, 14, 3),
      row(time + 2 * h, 14, 15, 8, 10, 4),
      row(time + 3 * h, 10, 11, 8, 9, 1),
      row(time + 4 * h),
      row(time + 6 * h)
    ]
  }
  assert.deepEqual(archivedBars(history, '4h'), [row(time, 10, 16, 8, 9, 10)])
  assert.deepEqual(archivedBars(history, '1m'), [])
})
test('自然月、闰年、周一开盘及跨年时区标签', () => {
  assert.equal(nextBucket(time, '1M'), Date.UTC(2024, 2, 1))
  assert.equal(bucketStart(Date.UTC(2024, 0, 7, 23), '1w'), Date.UTC(2024, 0, 1))
  assert.equal(chartDate(Date.UTC(2024, 11, 31, 16), 'Asia/Shanghai'), '2025-01-01 00:00')
  assert.equal(chartDate(Date.UTC(2024, 11, 31, 16), 'UTC'), '2024-12-31 16:00')
  assert.equal(dateInput('2024-02-29', 'Asia/Shanghai', '12:34'), Date.UTC(2024, 1, 29, 4, 34))
  assert.ok(Number.isNaN(dateInput('2023-02-29', 'UTC')))
  assert.equal(dateInput('2024-02-29', 'Asia/Shanghai', '23:59:59'), Date.UTC(2024, 1, 29, 15, 59, 59))
  assert.ok(Number.isNaN(dateInput('2024-02-29', 'UTC', '12:59:60')))
})
test('三日线按源数据的实际开盘时间定位，停盘空档保持为空', () => {
  const open = 1794787200000,
    rows = [row(open), row(open + 3 * DAY), row(open + 9 * DAY)]
  assert.notEqual(bucketStart(open, '3d'), open)
  assert.equal(firstVisibleBar(rows, { kind: 'point', time: open + 3 * DAY - 1 }, '3d'), 0)
  assert.equal(firstVisibleBar(rows, { kind: 'point', time: open + 3 * DAY }, '3d'), 1)
  assert.equal(
    firstVisibleBar(rows, { kind: 'range', start: open + 6 * DAY, end: open + 9 * DAY - 1 }, '3d'),
    -1
  )
  assert.equal(
    firstVisibleBar(rows, { kind: 'range', start: open + 5 * DAY, end: open + 9 * DAY }, '3d'),
    1
  )
  assert.deepEqual(archivedBars({ '1d': [row(open), row(open + DAY), row(open + 2 * DAY)] }, '3d'), [])
})
test('完整日历区间使用所选时区，覆盖跨年周、闰日和季度切换', () => {
  const now = Date.UTC(2024, 2, 31, 16, 30)
  const check = (id, zone, from, until) => {
    const v = presetRange(id, now, zone)
    assert.equal(v.start, Date.parse(from))
    assert.equal(v.end + 1, Date.parse(until))
  }
  check('prevQ', 'Asia/Shanghai', '2023-12-31T16:00Z', '2024-03-31T16:00Z')
  check('prevQ', 'UTC', '2023-10-01T00:00Z', '2024-01-01T00:00Z')
  check('prevW', 'Asia/Shanghai', '2024-03-24T16:00Z', '2024-03-31T16:00Z')
  check('yesterday', 'UTC', '2024-03-30T00:00Z', '2024-03-31T00:00Z')
  check('prevY', 'Asia/Shanghai', '2022-12-31T16:00Z', '2023-12-31T16:00Z')
  const cross = presetRange('prevW', Date.UTC(2025, 0, 6), 'UTC')
  assert.deepEqual([cross.start, cross.end + 1], [Date.UTC(2024, 11, 30), Date.UTC(2025, 0, 6)])
  assert.equal(presetRange('QTD', now, 'Asia/Shanghai').start, Date.UTC(2024, 2, 31, 16))
})
test('快捷日期区间选择适合屏幕的周期，历史定位保留原有粒度', () => {
  const now = Date.UTC(2024, 2, 31, 12)
  assert.equal(presetRange('1M', now, 'UTC').start, Date.UTC(2024, 1, 29))
  assert.equal(presetRange('YTD', now, 'Asia/Shanghai').start, Date.UTC(2023, 11, 31, 16))
  for (const [id] of presets) {
    const v = presetRange(id, now, 'UTC'),
      request = initialQuery(v, v.frame, now)
    assert.ok(request.startTime <= v.start && request.endTime === v.end && v.end <= now)
    assert.ok((v.end - request.startTime) / duration[v.frame] < 320)
  }
  assert.equal(rangePeriod(now - DAY + 1, now), '15m')
  const point = { kind: 'point', time: now - DAY }
  assert.equal(initialQuery(point, '1m', now).endTime, point.time + 34 * 60000)
  assert.equal(fitsView([row(time)], { kind: 'point', time: time + 25000 }, '1m'), true)
  assert.equal(
    fitsView([row(time)], { kind: 'range', start: time + DAY, end: time + 2 * DAY }, '1h'),
    false
  )
  assert.equal(periods.length, 16)
})

test('自然半年度按本地 1 月或 7 月切换，固定日线翻页跨闰日和年份', () => {
  const boundary = Date.UTC(2024, 5, 30, 16)
  for (const [zone, localStart, previousStart] of [
    ['Asia/Shanghai', '2024-07-01', '2024-01-01'],
    ['UTC', '2024-01-01', '2023-07-01']
  ]) {
    const current = presetRange('HTD', boundary, zone)
    const previous = presetRange('prevH', boundary, zone)
    assert.deepEqual([current.start, current.end], [dateInput(localStart, zone), boundary])
    assert.deepEqual([previous.start, previous.end], [dateInput(previousStart, zone), current.start - 1])
    assert.equal(adjacentRange(current, 1, zone, boundary), null)
    const now = Date.UTC(2025, 0, 22)
    const leap = fixedRange(calendarRange('2024-02-29', 'halfYear', zone, now), '1d')
    assert.equal(leap.end + 1 - leap.start, 182 * DAY)
    const second = adjacentRange(leap, 1, zone, now)
    assert.deepEqual([second.step.day, second.start, second.end, second.frame],
      ['2024-07-01', leap.end + 1, dateInput('2025-01-01', zone) - 1, '1d'])
    assert.deepEqual(adjacentRange(second, -1, zone, now), leap)
    const newYear = adjacentRange(second, 1, zone, now)
    assert.deepEqual([newYear.step.day, newYear.start, newYear.end, newYear.frame],
      ['2025-01-01', second.end + 1, now, '1d'])
    const oldest = calendarRange('2009-01-03', 'halfYear', zone, now)
    assert.equal(adjacentRange(oldest, -1, zone, now), null)
  }
})

test('日历旬按每月 1、11、21 日分界，在闰日、年末和当前时刻正确翻页', () => {
  const now = Date.UTC(2025, 0, 3, 8)
  for (const zone of ['UTC', 'Asia/Shanghai']) {
    for (const [day, from, next] of [
      ['2023-02-28', '2023-02-21', '2023-03-01'], ['2024-02-29', '2024-02-21', '2024-03-01'],
      ['2024-04-30', '2024-04-21', '2024-05-01'], ['2024-12-31', '2024-12-21', '2025-01-01'],
      ['2024-03-10', '2024-03-01', '2024-03-11'], ['2024-03-11', '2024-03-11', '2024-03-21']
    ]) {
      const current = fixedRange(calendarRange(day, 'monthThird', zone, now), '1d')
      assert.deepEqual([current.start, current.end], [dateInput(from, zone), dateInput(next, zone) - 1])
      const after = adjacentRange(current, 1, zone, now)
      assert.equal(after.start, current.end + 1)
      assert.deepEqual(adjacentRange(after, -1, zone, now), current)
    }
    const current = presetRange('currentThird', now, zone)
    const previous = presetRange('prevThird', now, zone)
    assert.deepEqual([previous.step.day, previous.end + 1, current.end], ['2024-12-21', current.start, now])
    assert.equal(adjacentRange(current, 1, zone, now), null)
    assert.equal(adjacentRange(calendarRange('2009-01-01', 'monthThird', zone, now), -1, zone, now), null)
  }
  const boundary = Date.UTC(2024, 1, 10, 16)
  assert.equal(presetRange('currentThird', boundary, 'Asia/Shanghai').step.day, '2024-02-11')
  assert.equal(presetRange('currentThird', boundary, 'UTC').step.day, '2024-02-01')
})

test('精确缩放只接受零至一百的整数百分比', () => {
  for (const raw of [0, '0', '37', '100']) assert.equal(parseChartPercent(raw), Number(raw))
  for (const raw of ['', '101', '1.5', '1e2', '-2', null]) assert.ok(Number.isNaN(parseChartPercent(raw)))
})

test('相邻日历按整月、季、周和年移动，回到本期只显示到现在', () => {
  const zone = 'Asia/Shanghai', now = Date.parse('2024-04-01T00:30:00+08:00')
  const month = presetRange('MTD', now, zone)
  const march = adjacentRange(month, -1, zone, now), feb = adjacentRange(march, -1, zone, now)
  assert.equal(rangeDateLabel(feb, zone), '2024-02-01 至 02-29')
  assert.ok((march.end - march.start + 1) / duration[march.frame] <= 135)
  assert.equal(feb.end + 1, march.start)
  assert.equal(adjacentRange(feb, 1, zone, now).end, march.end)
  const april = adjacentRange(march, 1, zone, now)
  assert.equal(april.end, now)
  assert.equal(april.frame, month.frame)
  assert.equal(adjacentRange(april, 1, zone, now), null)
  assert.equal(adjacentRange(march, -1, 'UTC', now).start, Date.UTC(2024, 1, 1))
  for (const [preset, start, end] of [
    ['yesterday', '2024-03-30', '2024-03-31'], ['prevW', '2024-03-18', '2024-03-25'],
    ['prevQ', '2023-10-01', '2024-01-01'], ['prevY', '2022-01-01', '2023-01-01']
  ]) {
    const previous = adjacentRange(presetRange(preset, now, zone), -1, zone, now)
    assert.equal(previous.start, dateInput(start, zone))
    assert.equal(previous.end + 1, dateInput(end, zone))
  }
})

test('滚动与自定义区间按原跨度翻页，首尾裁剪后仍能返回原区间', () => {
  const zone = 'UTC', now = Date.parse('2024-01-03T12:00:05.123Z')
  const custom = customRange({ fromDay: '2024-01-03', toDay: '2024-01-03',
    fromClock: '11:59:55', toClock: '12:00:05', zone, now })
  const earlier = adjacentRange(custom, -1, zone, now)
  assert.equal(earlier.end + 1, custom.start)
  assert.equal(earlier.end - earlier.start + 1, 11000)
  assert.equal(adjacentRange(custom, -1, zone, now, false).frame, '1m')
  assert.equal(rangeDateLabel(earlier, zone), '2024-01-03 11:59:44–11:59:54')
  assert.equal(rangeDateLabel({ start: Date.UTC(2023,11,31,23,59,58), end: Date.UTC(2024,0,1,0,0,3), timed: true }, zone),
    '2023-12-31 23:59:58 至 2024-01-01 00:00:03')
  assert.equal(adjacentRange(earlier, 1, zone, now).end, custom.end)
  assert.equal(adjacentRange(custom, 1, zone, now), null)
  const rolling = presetRange('1h', now, zone), previous = adjacentRange(rolling, -1, zone, now)
  assert.equal(previous.start, rolling.start - 3600000)
  const atFloor = customRange({ fromDay: '2009-01-02', toDay: '2009-01-04', zone, now })
  const clipped = adjacentRange(atFloor, -1, zone, now)
  assert.equal(clipped.start, dateInput('2009-01-01', zone))
  assert.equal(adjacentRange(clipped, 1, zone, now).start, atFloor.start)
  assert.equal(adjacentRange(clipped, -1, zone, now), null)
  assert.equal(adjacentRange(presetRange('all', now, zone), -1, zone, now), null)
})
test('区间秒线包含结束秒，分钟输入包含结束分钟，跨午夜遵循展示时区', () => {
  const zone = 'Asia/Shanghai',
    now = Date.UTC(2025, 0, 1, 6, 30, 16, 100)
  const range = (fields) =>
    customRange({ zone, now, fromDay: '2024-12-31', toDay: '2025-01-01', ...fields })
  const v = range({ fromClock: '23:59:45', toClock: '00:00:14' })
  assert.equal(v.end - v.start + 1, 30000)
  assert.equal(v.frame, '1s')
  assert.ok((v.start - initialQuery(v, v.frame, now).startTime) / 1000 >= 99)
  assert.equal(v.start, Date.UTC(2024, 11, 31, 15, 59, 45))
  assert.equal(
    range({ fromClock: '23:59:45', toClock: '00:00' }).end,
    Date.UTC(2024, 11, 31, 16, 0, 59, 999)
  )
  assert.equal(range({ fromClock: '23:59:45', toClock: '00:00:14', allowSeconds: false }).frame, '1m')
  assert.equal(range({}).end, now)
  assert.equal(range({ fromDay: '2025-01-01', fromClock: '14:30:16', toClock: '14:30:16' }).end, now)
  for (const fields of [
    { fromDay: '2023-02-29' },
    { fromClock: '23:59:60', toClock: '00:01' },
    { fromDay: '2025-01-01', fromClock: '14:30:10', toClock: '14:30:09' },
    { fromClock: '14:30:10', toClock: '14:30:17' }
  ])
    assert.throws(() => range(fields))
})
test('滚动与自然日历快捷区间支持年界、周一及闰月', () => {
  const now = Date.UTC(2024, 2, 3, 16, 0, 30)
  assert.equal(presetRange('1min', now, 'UTC').start, now - 59999)
  assert.equal(presetRange('1min', now, 'UTC', false).frame, '1m')
  for (const id of ['today', 'WTD'])
    assert.equal(presetRange(id, now, 'Asia/Shanghai').start, Date.UTC(2024, 2, 3, 16))
  assert.equal(presetRange('WTD', now, 'UTC').start, Date.UTC(2024, 1, 26))
  const previous = presetRange('prevM', now, 'Asia/Shanghai')
  assert.equal(previous.end + 1 - previous.start, 29 * DAY)
  assert.equal(previous.end + 1, presetRange('MTD', now, 'Asia/Shanghai').start)
  assert.equal(presetRange('prevM', Date.UTC(2025, 0, 1, 9), 'UTC').start, Date.UTC(2024, 11, 1))
})
test('横轴锚点使用绘图区内的蜡烛，缩放倍率受引擎范围限制', () => {
  const positions = []
  const viewport = Object.create(ChartViewport.prototype)
  viewport.chart = {
    getSize: () => ({ width: 300 }),
    getBarSpace: () => 5,
    getDataList: () => [{ timestamp: 100 }, { timestamp: 200 }],
    convertToPixel: ({ timestamp, dataIndex }) => ({
      x: timestamp === 150 ? 104 : dataIndex === 3 ? 2 : 285
    }),
    zoomAtCoordinate: (factor, point) => positions.push([factor, point.x])
  }
  viewport.visibleWindow = () => ({ from: 3, to: 39 })
  for (const [anchor, expected] of [
    ['left', 2],
    ['center', 150],
    ['right', 285],
    ['candle', 104]
  ]) {
    viewport.settings = { anchor }
    viewport.anchorTime = 150
    viewport.zoomTo(15)
    assert.deepEqual(positions.at(-1), [3, expected])
  }
  viewport.anchorTime = 300
  viewport.zoomTo(90)
  assert.deepEqual(positions.at(-1), [48 / 5, 150])
})
test('新市场少量样本居于右侧时，中心缩放保留最新一根', () => {
  const viewport = Object.create(ChartViewport.prototype)
  viewport.settings = { anchor: 'center' }
  viewport.chart = {
    getSize: () => ({ width: 320 }),
    getDataList: () => Array(6),
    convertToPixel: ({ dataIndex }) => ({ x: 230 + dataIndex * 14 })
  }
  viewport.visibleWindow = () => ({ from: 0, to: 6 })
  viewport.data = { view: { kind: 'latest' } }
  assert.equal(viewport.zoomX(), 300)
  viewport.data.view.kind = 'range'
  assert.equal(viewport.zoomX(), 265)
})
test('日期定位时松开十字光标仍显示该根的读数，移出视窗后显示屏内最后一根', () => {
  const selected = row(time),
    next = row(time + 60000),
    later = row(time + 120000)
  const rows = [selected, next, later],
    view = { kind: 'point', time: time + 20000 }
  const visible = { from: time, to: later[0], count: 3, last: later }
  assert.equal(candleForReadout(rows, null, visible, view, '1m'), selected)
  assert.equal(candleForReadout(rows, next, visible, view, '1m'), next)
  assert.equal(candleForReadout(rows, null, { ...visible, from: next[0] }, view, '1m'), later)
  assert.equal(candleForReadout(rows, null, visible, { kind: 'latest' }, '1m'), later)
})
test('切换周期保留定位秒，移出原时段后使用屏内实际成交，最新页继续跟随', () => {
  const first = Date.UTC(2024, 1, 29, 12)
  const range = { count: 3, from: first, to: first + 120000, center: first + 60000 }
  const point = { kind: 'point', time: first + 20000 }
  assert.equal(timeForFrameChange(point, range, first, '1m'), point.time)
  assert.equal(timeForFrameChange(point, range, first + 120000, '1m'), first + 120000)
  assert.equal(
    timeForFrameChange({ kind: 'point', time: first - DAY }, range, first - DAY, '1m'),
    range.center
  )
  assert.equal(timeForFrameChange({ kind: 'latest' }, range, null, '1m'), range.center)
  assert.equal(timeForFrameChange({ kind: 'latest' }, { ...range, atLatest: true }, first, '1m'), null)
  assert.equal(timeForFrameChange(point, {}, null, '1m'), point.time)
})
test('切换行情源保留日历区间、定位秒和横移日期，最新视窗继续跟随', () => {
  const center = Date.UTC(2024,1,29,16), latest = {kind:'latest'}
  const visible = {count:3,from:center-60000,center,to:center+60000,atLatest:false}
  for (const selection of [{kind:'point',time:center+73}, {kind:'range',start:center-120000,end:center}]) {
    assert.equal(viewForSourceChange(selection,visible,null,'1m','UTC'),selection)
  }
  assert.deepEqual(viewForSourceChange(latest,visible,center+60000,'1m','Asia/Shanghai'),
    {kind:'point',time:center+60000,label:'2024-03-01 00:01:00'})
  assert.equal(viewForSourceChange(latest,visible,center-120000,'1m','UTC').time,center)
  assert.equal(viewForSourceChange(latest,{...visible,atLatest:true},center,'1m','UTC'),latest)
  assert.equal(viewForSourceChange(latest,{count:0},null,'1m','UTC'),latest)
  assert.equal(viewForSourceChange(latest,{...visible,barCapacity:30},center,'1m','UTC').barCapacity,30)
  assert.deepEqual(viewForSourceChange(latest,{...visible,atLatest:true,barCapacity:120},null,'1m','UTC'),{kind:'latest',barCapacity:120})
})
test('重新加载另一行情源时，横轴按上一个视窗容量绘制，空白也计入容量',()=>{
  const v=Object.create(ChartViewport.prototype),spacing=[]
  v.chart={getSize:()=>({width:360}),setLeftMinVisibleBarCount:()=>{},setBarSpace:n=>spacing.push(n),scrollToRealTime:()=>{}}
  const rows=[[time,1,2,1,2,1],[time+60000,1,2,1,2,1]]
  v.fit({rows,frame:'1m',view:{kind:'latest',barCapacity:30}},false)
  v.fit({rows,frame:'1m',view:{kind:'latest',barCapacity:10000}},false)
  assert.deepEqual(spacing,[12,1])
})
test('区间首末根按当前柱宽贴到左右边缘，过期的定位指令不会移动新图', () => {
  const v=Object.create(ChartViewport.prototype), moves=[]
  let x=310, edgeIndex=0
  v.data={view:{fixedFrame:true}}
  v.key=12
  v.activity=0
  v.reportSoon=()=>{}
  v.visibleWindow=()=>({from:edgeIndex,to:edgeIndex+1})
  v.chart={getSize:()=>({width:360}),getBarSpace:()=>8,scrollToTimestamp:t=>{x=310;moves.push(t)},
    getDataList:()=>[{timestamp:100},{timestamp:700}],
    convertToPixel:()=>({x}),scrollByDistance:d=>{x+=d}}
  v.command({id:1,type:'rangeEdge',version:12,first:true,time:100})
  assert.equal(x,4)
  edgeIndex=1
  v.command({id:2,type:'rangeEdge',version:12,first:false,time:700})
  assert.equal(x,356)
  v.command({id:3,type:'rangeEdge',version:11,first:true,time:20})
  assert.deepEqual(moves,[100,700])
  edgeIndex=-1
  v.command({id:4,type:'rangeEdge',version:12,first:true,time:100})
  assert.equal(x,-4)
  v.alignRangeEdge(v.chart.getDataList(),v.visibleWindow())
  assert.equal(x,-4)
  edgeIndex=1
  v.alignRangeEdge(v.chart.getDataList(),v.visibleWindow())
  assert.equal(x,4)
  v.activity++
  v.alignRangeEdge(v.chart.getDataList(),{from:2,to:3})
  assert.equal(x,4)
})
test('价格网格省略多余尾零并保留极小价格、负百分比和原刻度坐标', () => {
  const texts = ['63,400.00000000', '0.000000030', '-0.0300%', '-0.000%', '0', '1e-12']
  const ticks = texts.map((text, i) => ({ text, value: String(i), coord: i * 13 }))
  const compact = priceGridTicks({defaultTicks:ticks})
  assert.deepEqual(compact.map(t=>t.text), ['63,400','0.00000003','-0.03%','0%','0','1e-12'])
  assert.deepEqual(compact.map(t=>[t.value,t.coord]),ticks.map(t=>[t.value,t.coord]))
  assert.deepEqual(ticks.map(t=>t.text),texts)
})
test('日期定位保留横轴密度并将选中蜡烛放到指定像素，两端保留完整烛身', () => {
  const v = Object.create(ChartViewport.prototype)
  v.focus = () => {}
  const rows = Array.from({ length: 100 }, (_, i) => [60000 * (i + 1), 1, 2, 1, 2, 1])
  let x = 0, space = 0, cross
  v.settings = { scale: 'normal' }
  v.chart = { getSize: () => ({ width: 400 }), setLeftMinVisibleBarCount() {},
    setRightMinVisibleBarCount() {}, setBarSpace(s) { space = s }, getBarSpace: () => space,
    scrollToRealTime() {}, scrollToTimestamp() { x = 383 }, convertToPixel: () => ({x, y: 10}),
    convertFromPixel: points => points.map(p => ({value:12-p.y})),
    scrollByDistance(delta) { x += delta }, executeAction(_, p) { cross = p.x } }
  for (const [percent, target] of [[0, 2], [25, 100], [73, 292], [100, 398]]) {
    v.fit({rows,frame:'1m',view:{kind:'point',time:rows[40][0]+9000,barCapacity:100,pointPercent:percent}},false)
    assert.equal(space, 4)
    assert.equal(cross, target)
    assert.equal(v.anchorTime, rows[40][0])
  }
})
test('可视统计只纳入屏内真实成交，变化以首根开盘与末根收盘计算', async () => {
  assert.equal(chartPct(-0.004512), '-0.0045%')
  assert.equal(chartPct(0.000000001), '+1.0e-9%')
  assert.equal(chartPct(0), '0.00%')
  const viewport = Object.create(ChartViewport.prototype)
  const rows = [
    [11, 11, 500, 3, 21, 2000],
    [12, 10, 17, 8, 14, 3],
    [13, 14, 21, 12, 15, 5],
    [14, 15, 100, 5, 16, 800]
  ].map(([timestamp, open, high, low, close, volume]) => ({ timestamp, open, high, low, close, volume }))
  viewport.chart = { getDataList: () => rows, getSize: () => ({ width: 360 }), getBarSpace: () => 5 }
  viewport.settings = { anchor: 'center' }
  viewport.visibleWindow = () => ({ from: 1, to: 3 })
  const sampled = new Promise((resolve) => {
    viewport.notify = resolve
  })
  viewport.reportSoon()
  const report = await sampled
  assert.deepEqual(report.stats, { high: 21, low: 8, volume: 8, change: 50 })
  assert.equal(report.barCapacity, 72)
  assert.deepEqual([report.from, report.to, report.count, report.atLatest], [12, 13, 2, false])
})
test('向右补历史后保留原蜡烛的像素坐标和右侧留白', () => {
  const viewport = Object.create(ChartViewport.prototype)
  let x = 243
  const request = { direction: 'backward', time: 13, version: 1 }
  viewport.visibleWindow = () => ({ from: 0, to: 2 })
  viewport.chart = {
    getDataList: () => [{ timestamp: 12 }, { timestamp: 13 }],
    convertToPixel: ({ timestamp }) => {
      assert.equal(timestamp, 13)
      return { x }
    },
    scrollByDistance: (distance) => {
      x += distance
    }
  }
  viewport.reportSoon = () => {}
  viewport.pending = {
    ...request,
    callback() {
      x -= 100
    }
  }
  viewport.addPage({ ...request, rows: [row(14)], more: true })
  assert.equal(x, 243)
  assert.equal(viewport.silent, false)
  viewport.data = { view: { kind: 'range' } }
  viewport.precision = () => {}
  viewport.activity = viewport.initialActivity = 1
  let fitted = 0
  viewport.fit = (seed, resetPrice) => {
    assert.equal(seed, viewport.data)
    assert.equal(resetPrice, false)
    fitted++
  }
  for (const activity of [1, 2]) {
    viewport.activity = activity
    viewport.pending = { ...request, callback() { x -= 100 } }
    viewport.addPage({ ...request, rows: [row(14)], more: true })
    assert.equal(fitted, 1)
  }
})

test('离线图表选择最近的同源数据，并区分末根开盘与实际采样时间', () => {
  const latest = { kind: 'latest' },
    prior = row(time),
    recent = row(time + 60000)
  const entry = { rows: [prior], asOf: time + 24831 }
  assert.deepEqual(chartSnapshot(entry, [recent], latest, '1m', {}), {
    rows: [recent],
    asOf: recent[0],
    status: 'snapshotOpen'
  })
  assert.deepEqual(chartSnapshot(entry, [], latest, '1m', {}), {
    rows: [prior],
    asOf: entry.asOf,
    status: 'snapshot'
  })
  const selection = { kind: 'range', start: time, end: time + 5000 }
  assert.deepEqual(
    chartSnapshot({ rows: [prior, recent], asOf: recent[0] + 1200 }, [], selection, '1m', {
      endTime: time + 5000
    }),
    { rows: [prior], asOf: time, status: 'snapshotOpen' }
  )
  assert.deepEqual(chartSnapshot(undefined, [], latest, '1m', {}), { rows: [], asOf: null, status: '' })
})

test('行情价格和成交量保留观测到的最小变化，旧成交仅显示到秒', () => {
  const bar = [time, 1.0001, 1.0003, 1, 1.0002, 0.00000001]
  assert.equal(candlePriceDigits(bar, 'USDT', 'spot'), 4)
  assert.equal(candlePriceDigits([time, 10, 10, 10, 10], 'USDT', 'venue-spot'), 2)
  assert.equal(
    candlePriceDigits([time, 0.00000001, 0.00000002, 0.00000001, 0.00000002], 'BTC', 'spot'),
    8
  )
  assert.equal(decimalPlaces(1.2e-8), 9)
  assert.equal(decimalPlaces(1.25e6), 0)
  const v = Object.create(ChartViewport.prototype),
    calls = []
  v.data = { source: 'spot' }
  v.settings = { unit: 'USDT' }
  v.chart = { setPriceVolumePrecision: (p, q) => calls.push([p, q]) }
  v.precision([[time, 1, 1, 1, 1, 2]], true)
  v.precision([bar])
  v.precision([bar])
  assert.deepEqual(calls, [
    [3, 3],
    [4, 8]
  ])
  const movement = candleMovement(bar, 4)
  assert.equal(movement.amount, '+0.0001')
  assert.equal(movement.change, 0.0001)
  assert.ok(Math.abs(movement.amplitude - 0.03 / 1.0001) < 1e-15)
  const stamp = Date.UTC(2024, 1, 29, 15, 59, 59)
  assert.equal(
    chartDate(stamp + 9, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss.SSS'),
    '2024-02-29 23:59:59.009'
  )
  assert.equal(chartDate(stamp, 'UTC', 'HH:mm:ss.SSS'), '15:59:59.000')
  assert.equal(chartDate(stamp, 'UTC', 'HH:mm:ss'), '15:59:59')
})
test('逐根跳过空段、沿成交顺序导航，锁定时指标与所选蜡烛一致', () => {
  const rows = [1, 3, 9, 21].map((t) => ({
    timestamp: t * 1000,
    open: 1,
    high: 2,
    low: 1,
    close: 2,
    volume: 1
  }))
  assert.deepEqual(
    [0, 2000, 3000, 22000].map((t) => candleIndexAt(rows, t)),
    [-1, 0, 1, 3]
  )
  const v = Object.create(ChartViewport.prototype),
    events = []
  v.chart = { getDataList: () => rows, setStyles: () => {}, scrollToDataIndex: () => {} }
  v.key = 2
  v.data = { remote: true, view: { kind: 'point' } }
  v.visibleWindow = () => ({ from: 0, to: 4 })
  v.notify = (e) => events.push(e)
  v.reportSoon = () => {}
  v.inspect(rows[2])
  v.focus(rows[0])
  assert.equal(v.pendingFocus[0], 9000)
  v.inspectStep(-1)
  assert.equal(v.inspectedTime, 3000)
  v.inspectStep(1)
  v.inspectStep(1)
  v.inspectStep(1)
  assert.deepEqual(events, [{ kind: 'inspectEdge', version: 2, direction: 1, time: 21000 }])
  v.command({ type: 'inspectAdjacent', id: 1, version: 2, origin: 9000, time: 3000 })
  assert.equal(v.inspectedTime, 21000)
  v.command({ type: 'inspectAdjacent', id: 2, version: 2, origin: 21000, time: 30000 })
  assert.equal(events.at(-1).kind, 'inspectLocate')
  const legend = visibleIndicatorLegend(
    {
      kLineDataList: rows,
      crosshair: { paneId: 'candle_pane', dataIndex: 0 },
      bounding: { width: 12 },
      xAxis: { convertFromPixel: () => 0 },
      indicator: {
        figures: [{ title: 'MA', type: 'line', key: 'a' }],
        result: rows.map((r) => ({ a: r.timestamp }))
      },
      defaultStyles: { lines: [{ color: 'red' }] }
    },
    21000,
    '1s',
    true
  )
  assert.equal(legend.values[0].value.text, 21000)
  v.inspect(null)
  clearTimeout(v.focusTimer)
})

test('行情时间更新时，锁定蜡烛立即读取同一批真实成交并保留历史选择', () => {
  const early = [time, 1, 1, 1, 1, 2],
    old = [time + 1000, 1, 2, 1, 2, 1],
    fresh = [time + 1000, 1, 3, 1, 3, 2],
    newest = [time + 2000, 3, 3, 3, 3, 1]
  const latest = { kind: 'latest' },
    initial = [early, old],
    recent = [early, fresh, newest],
    view = { last: old, atLatest: true }
  assert.equal(
    candleForReadout(initial, null, { ...view, inspection: { row: old } }, latest, '1s', recent),
    fresh
  )
  assert.equal(candleForReadout(initial, old, view, latest, '1s', recent), fresh)
  assert.equal(
    candleForReadout(initial, null, { ...view, inspection: { row: early } }, latest, '1s', recent),
    early
  )
  assert.equal(candleForReadout(initial, null, view, latest, '1s', recent), newest)
  assert.equal(candleForReadout(initial, null, { ...view, atLatest: false }, latest, '1s', recent), fresh)
})

test('历史日历按所选时区定位跨年周、闰月、自然季和年，翻页保持同一边界', () => {
  const now = Date.UTC(2026, 10, 21, 19, 15)
  for (const zone of ['UTC', 'Asia/Shanghai']) {
    for (const [day, unit, first, next] of [
      ['2025-01-01', 'week', '2024-12-30', '2025-01-06'],
      ['2024-02-29', 'month', '2024-02-01', '2024-03-01'],
      ['2024-02-29', 'quarter', '2024-01-01', '2024-04-01'],
      ['2024-12-31', 'quarter', '2024-10-01', '2025-01-01'],
      ['2024-12-31', 'year', '2024-01-01', '2025-01-01']
    ]) {
      const selected = calendarRange(day, unit, zone, now)
      assert.deepEqual([selected.start, selected.end], [dateInput(first, zone), dateInput(next, zone) - 1])
      assert.equal(selected.step.day, first)
      const forward = adjacentRange(selected, 1, zone, now)
      assert.equal(forward.start, selected.end + 1)
      assert.deepEqual(adjacentRange(forward, -1, zone, now), selected)
      assert.equal(selected.frame, rangePeriod(selected.start, selected.end))
    }
  }
  const partial = calendarRange('2026-11-22', 'month', 'Asia/Shanghai', now, false)
  assert.equal(partial.end, now)
  assert.equal(adjacentRange(partial, 1, 'Asia/Shanghai', now), null)
  assert.equal(calendarRange('2009-01-01', 'week', 'UTC', now).start, dateInput('2009-01-01', 'UTC'))
  for (const bad of ['2008-12-31', '2023-02-29', '2026-11-23'])
    assert.throws(() => calendarRange(bad, 'week', 'Asia/Shanghai', now), /日期/)
})

test('自定左右比例围绕绘图区的指定像素缩放，落在空白处时吸附到实际蜡烛', () => {
  const viewport = Object.create(ChartViewport.prototype)
  let positions = [10, 390]
  viewport.chart = { getSize: () => ({ width: 400 }), getBarSpace: () => 5,
    convertToPixel: ({ dataIndex }) => ({ x: positions[dataIndex] }), getDataList: () => [1,2] }
  viewport.visibleWindow = () => ({ from: 0, to: positions.length })
  viewport.settings = { anchor: 'ratio' }
  for (const [percent, pixel] of [[0,10],[25,100],[37,148],[50,200],[75,300],[100,390]]) {
    viewport.settings.anchorPercent = percent
    assert.equal(viewport.zoomX(), pixel)
  }
  positions = [300, 380]
  viewport.settings.anchorPercent = 15
  assert.equal(viewport.zoomX(), 300)
  positions = []
  assert.equal(viewport.zoomX(), 60)
})

test('成交时间戳小数、秒、毫秒、微秒、纳秒与带偏移的 ISO 日期定位同一根 K 线', () => {
  const ms=Date.UTC(2024,1,29,7,45,10,999), sec=Math.floor(ms/1000)
  for(const raw of [String(ms),String(ms)+'999',String(ms)+'999999',sec+'.999999999','2024-02-29T07:45:10.999999Z','2024-02-29T15:45:10.999+08:00',' 2024-02-29T02:15:10.999-05:30 ']) {
    const t=marketTimestamp(raw)
    assert.equal(t,ms)
    assert.equal(bucketStart(t,'1s'),ms-999)
    assert.equal(chartDate(t,'Asia/Shanghai','YYYY-MM-DD HH:mm:ss.SSS'),'2024-02-29 15:45:10.999')
    assert.equal(timeForFrameChange({kind:'point',time:t},{count:4,from:ms-1999,to:ms+1001},ms-999,'1s'),t)
  }
  assert.equal(marketTimestamp(String(sec)),ms-999)
  assert.equal(marketTimestamp(sec+'.01'),ms-989)
  assert.equal(marketTimestamp('2024-03-01T01:00:00+08:00'),Date.UTC(2024,1,29,17))
  for(const raw of [null,'','1e12',String(ms)+'12','2024-02-30T07:00:00Z','2023-02-29T15:00:00Z','2024-02-29T24:00:00Z','2024-02-29T15:00:00','2024-02-29T15:00:00+08:85'])assert.ok(Number.isNaN(marketTimestamp(raw)))
})
