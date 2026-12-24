import { init, dispose, registerYAxis } from './renderer.js'
import {
  chartClockLabel,
  candlePriceDigits,
  decimalPlaces,
  candleIndexAt,
  firstVisibleBar,
  readRuler,
  nextBucket
} from '../../utils/chart.js'
import { studies, studyLookback, wilderRsi } from '../../utils/studies.js'
import { num } from '../../utils/pricePrecision.js'
import { rangeTradeActivity } from '../../utils/tradeActivity.js'
import { OrderLineDrag } from './orderLineDrag.js'
import { OrderReference } from './orderReference.js'
import { AccountMarks } from './accountMarks.js'
import { registerRangeRuler } from './rangeRuler.js'
import { DrawingObjects } from './drawingObjects.js'
import { anchorCount, drawingAnchor } from '../../utils/chartDrawings.js'

const main = 'candle_pane',
  green = '#0d9976',
  red = '#d44d64'
const tickMargin = 4
const clamp = (x, min, max) => Math.max(min, Math.min(max, x))
export function priceGridTicks({ defaultTicks }) {
  return defaultTicks.map(tick => {
    const parts = /^(-?[\d,]+)\.(\d+)(%?)$/.exec(tick.text)
    if (!parts) return tick
    const fraction = parts[2].replace(/0+$/, '')
    const whole = parts[1] === '-0' && !fraction ? '0' : parts[1]
    return { ...tick, text: whole + (fraction ? '.' + fraction : '') + parts[3] }
  })
}
const priceAxis = { name: 'exchangePriceAxis', createTicks: priceGridTicks }
const candle = ([timestamp, open, high, low, close, volume, activity]) => ({
  timestamp,
  open,
  high,
  low,
  close,
  volume,
  activity
})
const values = (r) => {
  const row = [r.timestamp, r.open, r.high, r.low, r.close, r.volume || 0]
  if (r.activity) row.push(r.activity)
  return row
}
// Without a crosshair the library's default legend follows the last buffered candle.
// Historical paging can place that candle hours beyond the visible right edge.
export function visibleIndicatorLegend(
  { kLineDataList: rows, indicator, crosshair, bounding, xAxis, defaultStyles },
  selectedTime,
  frame,
  locked = false
) {
  if (!rows.length || (crosshair.paneId && !locked)) return {}
  const first = Math.max(0, xAxis.convertFromPixel(0.5))
  const last = Math.min(rows.length - 1, xAxis.convertFromPixel(bounding.width - 0.5))
  if (!locked && first > last) return { values: [] }
  const found = Number.isFinite(selectedTime) ? candleIndexAt(rows, selectedTime) : -1
  let index = last
  if (locked) {
    if (found < 0 || rows[found].timestamp !== selectedTime) return { values: [] }
    index = found
  } else if (found >= first && found <= last && selectedTime < nextBucket(rows[found].timestamp, frame)) {
    index = found
  }
  if (index === crosshair.dataIndex) return {}
  const point = (i) => ({ kLineData: rows[i], indicatorData: indicator.result[i] })
  const data = { prev: point(index - 1), current: point(index), next: point(index + 1) }
  let line = 0
  const legends = []
  for (const figure of indicator.figures) {
    if (!figure.title) continue
    const palette = defaultStyles.lines
    const baseColor =
      figure.type === 'line' ? palette[line++ % palette.length].color : defaultStyles.bars[0].noChangeColor
    const color = figure.styles?.(data, indicator, defaultStyles)?.color || baseColor
    const value = data.current.indicatorData?.[figure.key]
    legends.push({
      title: { text: figure.title, color },
      value: { text: Number.isFinite(value) ? value : '—', color }
    })
  }
  return { values: legends }
}
const axisStyle = {
  axisLine: { color: '#e8ebed' },
  tickLine: { show: false },
  tickText: { size: 10, color: '#74818b', family: 'Arial, sans-serif' }
}
const styles = {
  grid: {
    horizontal: { color: '#edf0f2', style: 'dashed', dashedValue: [3, 4] },
    vertical: { color: '#f1f3f4', style: 'dashed', dashedValue: [3, 5] }
  },
  candle: {
    bar: {
      upColor: green,
      downColor: red,
      upWickColor: green,
      downWickColor: red,
      upBorderColor: green,
      downBorderColor: red
    },
    area: {
      lineColor: '#bf951e',
      lineSize: 1.7,
      value: 'close',
      backgroundColor: [
        { offset: 0, color: 'rgba(232,185,62,.22)' },
        { offset: 1, color: 'rgba(232,185,62,.01)' }
      ]
    },
    tooltip: { showRule: 'none' },
    priceMark: {
      last: {
        upColor: green,
        downColor: red,
        text: { size: 10 },
        line: { size: 1, dashedValue: [3, 3] }
      },
      high: { textSize: 10, color: '#5c6872' },
      low: { textSize: 10, color: '#5c6872' }
    }
  },
  indicator: {
    bars: [{ upColor: green, downColor: red, noChangeColor: '#97a1a9' }],
    ohlc: { upColor: green, downColor: red },
    lines: [
      { color: '#c99818', size: 1.2 },
      { color: '#9466c4', size: 1.2 },
      { color: '#4b8eae', size: 1.2 },
      { color: '#c57046', size: 1.1 }
    ],
    tooltip: {
      defaultValue: '—',
      showParams: false,
      text: { size: 10, color: '#59646f', marginTop: 3, marginBottom: 1, marginLeft: 5, marginRight: 4 }
    }
  },
  xAxis: { ...axisStyle, size: 26 },
  yAxis: { ...axisStyle, position: 'right' },
  separator: { size: 1, color: '#e8ecee', activeBackgroundColor: '#f3ecd2' },
  crosshair: {
    horizontal: { line: { color: '#85919a' }, text: { backgroundColor: '#4f5f6b', size: 10 } },
    vertical: { line: { color: '#85919a' }, text: { backgroundColor: '#4f5f6b', size: 10 } }
  },
  overlay: { line: { color: '#997318', size: 1.4 }, point: { color: '#b58d24', borderColor: '#fff' } }
}

export class ChartViewport {
  constructor(el, notify) {
    this.el = el
    this.notify = notify
    this.chart = null
    this.key = 0
    this.zoomY = 1
    this.settings = {
      type: 'candle_solid',
      scale: 'normal',
      anchor: 'center',
      zone: 'Asia/Shanghai',
      main: 'MA',
      sub: 'NONE',
      volume: true,
      unit: 'USDT'
    }
    this.panes = {}
    this.stops = []
    this.silent = false
    this.activity = 0
    const markActivity = () => {
      this.activity++
    }
    for (const type of ['pointerdown', 'wheel']) {
      el.addEventListener(type, markActivity, { passive: true })
      this.stops.push(() => el.removeEventListener(type, markActivity))
    }

    this.resize = () => {
      if (!this.el.isConnected || !this.el.clientWidth || !this.el.clientHeight) return
      const changedWidth = this.width !== this.el.clientWidth
      this.width = this.el.clientWidth
      if (!this.chart) this.mount()
      else {
        const selected = this.pendingFocus
        this.chart.resize()
        this.paintAccountSoon()
        if (changedWidth && this.keepsHorizontalFit())
          this.fit(this.data, false)
        this.restorePointCursor(selected)
      }
    }
    if (typeof ResizeObserver !== 'undefined') {
      this.observer = new ResizeObserver(this.resize)
      this.observer.observe(el)
    }
    window.addEventListener('resize', this.resize)
    this.frame = requestAnimationFrame(this.resize)
  }
  mount() {
    registerRangeRuler()
    registerYAxis(priceAxis)
    this.chart = init(this.el, {
      locale: 'zh-CN',
      timezone: this.settings.zone,
      styles,
      thousandsSeparator: ',',
      customApi: {
        formatDate: (_intl, ts, pattern, type) => {
          if (type !== 2)
            return chartClockLabel(
              ts,
              this.settings.zone,
              this.data?.frame === '1s' ? 'YYYY-MM-DD HH:mm:ss' : 'YYYY-MM-DD HH:mm'
            )
          if (this.data?.frame === '1s' && pattern.includes('mm'))
            return chartClockLabel(ts, this.settings.zone, 'HH:mm:ss', true)
          return chartClockLabel(ts, this.settings.zone, pattern, true)
        }
      }
    })
    if (!this.chart) return
    this.chart.setPaneOptions({ id: main, axisOptions: { name: priceAxis.name } })
    this.chart.setRightMinVisibleBarCount(3)
    this.chart.setLeftMinVisibleBarCount(3)
    this.chart.setOffsetRightDistance(14)
    this.chart.subscribeAction('onVisibleRangeChange', () => this.reportSoon())
    this.chart.subscribeAction('onZoom', () => {
      if (!this.fittingBarCount) this.requestedBarCount = null
    })
    this.chart.subscribeAction('onPaneDrag', () => this.reportSoon())
    this.chart.subscribeAction('onCrosshairChange', (e) => {
      if (e?.kLineData) this.focus(e.kLineData)
    })
    this.chart.subscribeAction('onCandleBarClick', (e) => {
      if (e?.data) this.focus(e.data.current || e.data)
    })
    const leave = () => this.focus(null)
    this.el.addEventListener('mouseleave', leave)
    this.stops.push(() => this.el.removeEventListener('mouseleave', leave))
    this.chart.setLoadDataCallback((p) => this.need(p))
    this.configure(this.settings, true)
    this.pickAnchor(this.chart.getDom(main, 'main'))
    this.axisDrag(this.chart.getDom(main, 'yAxis'), 'y')
    this.axisDrag(this.chart.getDom('x_axis_pane', 'main'), 'x')
    if (this.data) this.replace(this.data)
  }
  configure(s, first = false) {
    const prev = this.settings
    this.settings = s
    if (!s.accountMarks) this.reportedAccountWindow = null
    if (!s.accountMarks && !s.positionLines) this.clearAccountLayer()
    if (!this.chart) return
    const ref = s.orderReference
    const refKey = ref ? [ref.symbol, ref.source, ref.interval, ref.openTime, ref.price, ref.label].join('/') : ''
    if ((this.referenceKey || '') !== refKey) {
      this.referenceKey = refKey
      this.referenceLayer?.destroy()
      this.referenceLayer = ref ? new OrderReference(this.chart, ref, () => this.reportSoon()) : null
    }
    if (first || s.zone !== prev.zone) this.chart.setTimezone(s.zone)
    this.applyChartType()
    if (first || s.scale !== prev.scale || s.axis !== prev.axis || s.reverse !== prev.reverse) {
      this.chart.setStyles({ yAxis: { type: s.scale, position: s.axis || 'right', reverse: !!s.reverse, tickText: { marginEnd: tickMargin } } })
      if (first || s.scale !== prev.scale) this.setPriceZoom(1)
    }
    this.lookback = 0
    for (const [key, name, height] of [
      ['main', s.main, 0],
      ['vol', s.volume ? 'VOL' : 'NONE', 57],
      ['osc', s.sub, 75]
    ]) {
      const previous = this.panes[key]
      const calcParams = s.parameters?.[name] || studies[name]?.defaults
      const signature = calcParams?.join(',')
      this.lookback = Math.max(this.lookback, studyLookback(name, calcParams))
      if (previous?.name === name && previous.signature === signature) continue
      const indicator = { name, calcParams }
      if (name === 'RSI') {
        indicator.calc = wilderRsi
        indicator.figures = calcParams.map((p, i) => ({
          key: 'rsi' + (i + 1),
          title: 'RSI' + p + ': ',
          type: 'line'
        }))
      }
      if (previous?.name === name) {
        this.chart.overrideIndicator(indicator, previous.id)
        previous.signature = signature
        continue
      }
      if (previous?.id) this.chart.removeIndicator(previous.id, previous.name)
      indicator.createTooltipDataSource = (args) =>
        visibleIndicatorLegend(
          args,
          this.inspectedTime ??
            this.pendingFocus?.[0] ??
            (this.data?.view.kind === 'point' ? this.data.view.time : null),
          this.data?.frame,
          this.inspectedTime != null
        )
      const pane =
        key === 'main' ? { id: main } : { id: 'exchange_' + key, height, minHeight: 40, dragEnabled: true }
      const id = calcParams ? this.chart.createIndicator(indicator, key === 'main', pane) : null
      this.panes[key] = { name, id, signature }
    }
    if (this.data && s.unit !== prev.unit) this.precision(this.data.rows, true)
    this.reportSoon()
  }
  applyChartType() {
    const { type, zoomToArea } = this.settings
    const space = zoomToArea && type !== 'area' && type !== 'line' ? this.chart.getBarSpace() : Infinity
    // Separate entry and exit thresholds keep a changing axis width from flickering at the boundary.
    this.autoArea = space <= 3 || (this.autoArea === true && space < 4)
    const display = this.autoArea ? 'area' : type
    if (display === this.displayType) return
    this.displayType = display
    this.chart.setStyles({ candle: {
      type: display === 'line' ? 'area' : display,
      area: { backgroundColor: display === 'line' ? 'transparent' : styles.candle.area.backgroundColor }
    } })
  }
  countdownAnchor(last) {
    if (!this.settings.countdown || !last) return null
    const axis = this.chart.getDom(main, 'yAxis')?.getBoundingClientRect()
    if (!axis?.height) return null
    const host = this.el.getBoundingClientRect()
    const priceY = this.chart.convertToPixel({ value: last.close }, { paneId: main }).y
    if (!Number.isFinite(priceY)) return null
    // The chart pins the last-price badge to 5–98% of the pane even when the price is out of view.
    const y = clamp(priceY, axis.height * 0.05, axis.height * 0.98)
    const text = this.chart.getStyles().candle.priceMark.last.text
    const gap = Math.ceil((text.size + text.paddingTop + text.paddingBottom) / 2) + 1
    const top = axis.top - host.top + (y + gap + 18 <= axis.height ? y + gap : Math.max(0, y - gap - 18))
    const side = this.settings.axis === 'left' ? 'left' : 'right'
    return { top: Math.round(top), [side]: Math.max(0, Math.round(side === 'left' ? axis.left - host.left : host.right - axis.right)) }
  }
  precision(rows, reset = false) {
    if (!this.chart || !this.data || !rows.length) return
    const src = this.data.source
    let price = reset ? 0 : this.priceDigits || 0
    let volume = reset ? (src === 'venue-spot' || src === 'venue-perp' ? 4 : 3) : this.volumeDigits || 3
    for (const row of rows) {
      price = Math.max(price, candlePriceDigits(row, this.settings.unit, src))
      volume = Math.max(volume, decimalPlaces(row[5]))
    }
    if (price !== this.priceDigits || volume !== this.volumeDigits) {
      this.priceDigits = price
      this.volumeDigits = volume
      this.chart.setPriceVolumePrecision(price, volume)
    }
  }
  replace(data) {
    const same = this.key === data.version
    if (!same) {
      this.clearAccountLayer()
      this.requestedBarCount = null
    }
    if (!same && this.chart?.getStyles?.().yAxis.tickText.marginEnd > tickMargin)
      this.chart.setStyles({ yAxis: { tickText: { marginEnd: tickMargin } } })
    if (!same) this.requestedInspection = data.view.inspectAt ?? null
    const inspectAt = (same ? this.inspectedTime : null) ?? this.requestedInspection
    const keep =
      this.initialActivity !== undefined &&
      this.activity !== this.initialActivity &&
      this.data?.version === data.version &&
      this.chart?.getDataList().length > 0
    const previousRange = keep ? this.visibleWindow() : null
    const anchor = keep ? this.chart.getDataList()[previousRange.to - 1]?.timestamp : null
    const anchorX = () => this.chart.convertToPixel({ timestamp: anchor }, { paneId: main }).x
    const rightDistance = anchor ? this.chart.getSize(main, 'main').width - anchorX() : 0
    const spacing = keep ? this.chart.getBarSpace() : 0,
      height = keep ? this.zoomY : 1
    if (this.key !== data.version) this.anchorTime = null
    if (!same) this.endPick()
    this.data = data
    this.candleRevision = data.revision
    this.key = data.version
    this.pending = null
    this.deferredPage = null
    this.earliest = null
    this.noNextTime = null
    if (!this.chart) return
    this.silent = true
    if (!this.drawings) {
      this.drawings = new DrawingObjects(this.chart, () => this.settings.magnet || 'normal',
        () => this.reportSoon(), (items, error) => this.notify({
          kind:'drawingList', version:this.key, symbol:this.data.symbol, source:this.data.source, items, error
        }))
    }
    this.drawings.open('exchange.drawings.v1.' + data.source + '.' + data.symbol)
    this.focus(null)
    this.precision(data.rows, true)
    const bars = data.rows.map(candle)
    this.chart.applyNewData(bars, data.remote && bars.length > 0)
    const picked = Number.isFinite(inspectAt) ? bars[candleIndexAt(bars, inspectAt)] : null
    if (picked && inspectAt < nextBucket(picked.timestamp, data.frame)) {
      this.requestedInspection = null
      this.inspect(picked)
    } else {
      this.inspect(null)
      if (same && data.remote && data.view.kind === 'latest' && Number.isFinite(inspectAt))
        this.notify({ kind: 'inspectLocate', version: this.key, time: inspectAt })
    }
    const position = () => {
      if (keep) {
        this.chart.setBarSpace(spacing)
        const within =
          anchor &&
          data.rows.length &&
          anchor >= data.rows[0][0] &&
          anchor <= data.rows[data.rows.length - 1][0]
        if (within) {
          this.chart.scrollToTimestamp(anchor)
          // Preserve fractional bar spacing as well as the candle under the right edge.
          this.chart.scrollByDistance(this.chart.getSize(main, 'main').width - rightDistance - anchorX())
        } else this.chart.scrollToRealTime()
        this.setPriceZoom(height)
      } else this.fit(data)
    }
    position()
    if (!keep) this.initialActivity = this.activity
    const activity = this.activity
    if (this.fitFrame) cancelAnimationFrame(this.fitFrame)
    this.fitFrame = requestAnimationFrame(() => {
      this.fitFrame = requestAnimationFrame(() => {
        if (this.chart && this.data === data && activity === this.activity) {
          this.silent = true
          position()
          this.silent = false
          this.reportSoon()
        }
      })
    })
    this.silent = false
    this.reportSoon()
  }
  fit(data, resetPrice = true) {
    const rows = data.rows,
      view = data.view
    if (!rows.length) return
    const w =
      this.chart.getSize(main, 'main')?.width ||
      this.chart.getDom(main, 'main')?.clientWidth ||
      this.el.clientWidth - 60
    this.fittedWidth = w
    const placed = view.kind === 'point' && Number.isInteger(view.pointPercent)
    this.chart.setRightMinVisibleBarCount?.(placed ? 1 : 3)
    if (view.kind === 'range') {
      const exact = view.savedWindow ? rows.findIndex(r=>r[0]===view.start) : -1
      const first = exact>=0 ? exact : firstVisibleBar(rows, view, data.frame)
      const visible = Math.max(1, rows.length - Math.max(0, first))
      this.chart.setLeftMinVisibleBarCount(Math.min(3, visible))
      const saved = view.savedWindow && view.barCapacity>0 && Number.isFinite(view.firstFraction)
      this.chart.setBarSpace(clamp(w / (saved ? view.barCapacity : visible), 1, 48))
      this.chart.scrollToTimestamp(rows[rows.length - 1][0])
      // Very short ranges reach the library's maximum candle width. Keep the
      // indicator warm-up offscreen and leave the unused space after the range.
      const space = this.chart.getBarSpace()
      // Fractional candle widths can leave one warm-up bar inside the first
      // screen pixel. Recheck the first requested candle after layout.
      this.rangeEdge = !view.savedWindow && first >= 0 && space * visible <= w + 1e-6
        ? { first: true, time: rows[first][0], version: data.version, activity: this.activity }
        : null
      if (first >= 0 && (saved || space * visible < w - 1)) {
        const x = this.chart.convertToPixel({ timestamp: rows[first][0] }, { paneId: main }).x
        this.chart.scrollByDistance((saved ? view.firstFraction*w : space/2) - x)
      }
    } else {
      this.chart.setLeftMinVisibleBarCount(placed ? 1 : 3)
      const standard = w < 480 ? 5.6 : 7.2
      let space = standard
      if (view.barCapacity > 0) space = clamp(w / view.barCapacity, 1, 48)
      else if (view.kind === 'latest') space = clamp((w - 14) / rows.length, standard, 28)
      this.chart.setBarSpace(space)
      this.chart.scrollToRealTime()
      if (view.kind === 'point') {
        const idx = firstVisibleBar(rows, view, data.frame)
        if (idx >= 0) {
          this.anchorTime = rows[idx][0]
          if (placed) {
            this.chart.scrollToTimestamp(rows[idx][0])
            const x = this.chart.convertToPixel({ dataIndex: idx }, { paneId: main }).x
            const margin = Math.min(w / 2, this.chart.getBarSpace() / 2)
            const target = clamp(w * view.pointPercent / 100, margin, w - margin)
            this.chart.scrollByDistance(target - x)
          } else this.chart.scrollToDataIndex(idx + Math.floor(w / this.chart.getBarSpace() / 2))
          this.placePointCursor(rows[idx])
          this.focus(candle(rows[idx]))
        }
      }
    }
    if (resetPrice) this.setPriceZoom(1)
  }
  placePointCursor(row) {
    const pane = { paneId: main }
    const price = row[4]
    const point = this.chart.convertToPixel({ timestamp: row[0], value: price }, pane)
    // The renderer rounds price to a whole pixel. Interpolate inside that pixel so the
    // automatic crosshair displays the candle's exact close, including on log scales.
    const [a, b] = this.chart.convertFromPixel([point, { ...point, y: point.y + 1 }], pane)
    const fraction = this.settings.scale === 'log'
      ? Math.log(price / a.value) / Math.log(b.value / a.value)
      : (price - a.value) / (b.value - a.value)
    if (Number.isFinite(fraction) && Math.abs(fraction) <= 1) point.y += fraction
    this.chart.executeAction('onCrosshairChange', { ...pane, ...point })
  }
  restorePointCursor(selected) {
    if (this.cursorFrame) cancelAnimationFrame(this.cursorFrame)
    const data = this.data
    if (data?.view.kind !== 'point' || this.inspectedTime != null) return
    const row = selected || (this.keepsHorizontalFit() && data.rows[firstVisibleBar(data.rows, data.view, data.frame)])
    if (!row) return
    const activity = this.activity
    // Android lays out the canvas after its container. Its crosshair retains the old pixel
    // coordinate, so project the selected candle again once the resized time axis has settled.
    this.cursorFrame = requestAnimationFrame(() => {
      this.cursorFrame = requestAnimationFrame(() => {
        this.cursorFrame = null
        if (!this.chart || this.data !== data || this.activity !== activity || this.inspectedTime != null) return
        if (this.pendingFocus && this.pendingFocus[0] !== row[0]) return
        const { x } = this.chart.convertToPixel({ timestamp: row[0] }, { paneId: main })
        if (x >= 0 && x < this.chart.getSize(main, 'main').width) this.placePointCursor(row)
      })
    })
  }
  need({ type, data, callback }) {
    if (this.silent && data) {
      const current = this.data
      Promise.resolve().then(() => {
        if (this.chart && this.data === current) callback([], true)
      })
      return
    }
    if (!this.data?.remote || !data || !this.data.rows.length) {
      callback([], false)
      return
    }
    if (type === 'backward' && this.data.view.kind === 'latest') {
      callback([], false)
      return
    }
    // The chart can reach its edge while indicator history is already in flight.
    if (this.pending) {
      if (this.pending.direction === type && this.pending.time === data.timestamp)
        this.pending.callback = callback
      else this.deferredPage = { type, data, callback }
      return
    }
    const request = { kind: 'page', version: this.key, time: data.timestamp, direction: type }
    this.pending = { ...request, callback }
    this.notify(request)
  }
  addPage(reply) {
    const req = this.pending
    if (!req || req.version !== reply.version || req.time !== reply.time || req.direction !== reply.direction)
      return
    this.pending = null
    this.precision(reply.rows)
    if (req.direction === 'forward' && !reply.more)
      this.earliest = reply.rows.length ? reply.rows[0][0] : req.time
    if (req.direction === 'backward' && reply.rows.length) {
      const row = this.chart.getDataList()[this.visibleWindow().to - 1]
      const pixel = () => this.chart.convertToPixel({ timestamp: row.timestamp }, { paneId: main }).x
      const before = row ? pixel() : null
      this.silent = true
      req.callback(reply.rows.map(candle), reply.more)
      // Appending can round the old right edge to a whole pixel at fractional
      // candle widths. Keep an untouched date range on its original timestamps.
      if (this.keepsHorizontalFit()) this.fit(this.data, false)
      else if (before !== null) this.chart.scrollByDistance(before - pixel())
      this.silent = false
    } else req.callback(reply.rows.map(candle), reply.more)
    if (this.deferredPage) {
      const page = this.deferredPage
      this.deferredPage = null
      this.need(page)
    }
    this.reportSoon()
  }
  warmIndicators(rows, from) {
    const first = rows[0]
    if (
      !first ||
      !this.data?.remote ||
      this.silent ||
      this.pending ||
      from >= this.lookback ||
      first.timestamp === this.earliest
    )
      return
    this.need({
      type: 'forward',
      data: first,
      callback: (earlier, more) => this.chart.applyMoreData(earlier, more)
    })
  }
  update(tail) {
    if (!this.chart || tail.version !== this.key || tail.revision <= this.candleRevision) return
    if (tail.baseRevision !== this.candleRevision) {
      this.notify({ kind: 'resync', version: this.key })
      return
    }
    this.candleRevision = tail.revision
    this.precision(tail.rows)
    const data = this.chart.getDataList(),
      end = data[data.length - 1]?.timestamp || 0
    for (const row of tail.rows) {
      if (row[0] < end) continue
      const next = candle(row)
      this.chart.updateData(next)
      if (row[0] === this.pendingFocus?.[0]) this.focus(next)
    }
    this.reportSoon()
  }
  visibleWindow() {
    const length = this.chart.getDataList().length
    const width = this.chart.getSize(main, 'main')?.width
    if (!length || !width) return { from: 0, to: 0 }
    // The library's render range includes extra bars just outside the clipping rectangle.
    const [left, right] = this.chart.convertFromPixel([{ x: 0.5 }, { x: width - 0.5 }], { paneId: main })
    if (!left || !right) {
      const { from, to } = this.chart.getVisibleRange()
      return { from: clamp(from, 0, length), to: clamp(to, 0, length) }
    }
    return { from: clamp(left.dataIndex, 0, length), to: clamp(right.dataIndex + 1, 0, length) }
  }
  alignRangeEdge(rows, range) {
    const edge = this.rangeEdge
    if (!edge || edge.version !== this.key || edge.activity !== this.activity) return range
    const target = candleIndexAt(rows, edge.time)
    if (rows[target]?.timestamp !== edge.time) return range
    const current = edge.first ? range.from : range.to - 1
    if (current === target) {
      edge.previous = null
      return range
    }
    // An async indicator layout or history prepend can change the plot width
    // after a jump. Align against the actual visible data until the next gesture.
    const width = this.chart.getSize(main, 'main')?.width
    const previous = edge.previous
    if (previous && previous.width === width && previous.current === current && previous.target === target)
      return range
    edge.previous = {width,current,target}
    this.chart.scrollByDistance((current - target) * this.chart.getBarSpace())
    return this.visibleWindow()
  }
  clearAccountLayer() {
    this.reportedAccountWindow = null
    if (this.accountFrame != null) cancelAnimationFrame(this.accountFrame)
    this.accountFrame = null
    this.accountLayer?.destroy()
    this.accountLayer = null
  }
  setAccount(packet) {
    if (!packet.enabled || this.accountPacket?.orderEpoch !== packet.orderEpoch) this.orderDrag?.cancel()
    this.accountPacket = packet.enabled ? packet : null
    if (!this.accountPacket) this.clearAccountLayer()
    else this.paintAccountSoon()
  }
  paintAccountSoon() {
    if (
      this.accountFrame ||
      !this.chart ||
      !(this.settings.accountMarks || this.settings.positionLines) ||
      !this.accountPacket
    )
      return
    this.accountFrame = requestAnimationFrame(() => {
      this.accountFrame = null
      const packet = this.accountPacket
      if (
        !packet ||
        packet.version !== this.key ||
        !(this.settings.accountMarks || this.settings.positionLines) ||
        this.data?.source !== packet.source
      ) {
        this.clearAccountLayer()
        return
      }
      if (!this.accountLayer) this.accountLayer = new AccountMarks(this.chart, () => this.reportSoon())
      if (this.accountLayer.packet !== packet) {
        this.accountLayer.set(packet)
        this.accountLayer.packet = packet
      }
      const rows = this.chart.getDataList(),
        range = this.visibleWindow()
      this.accountLayer.draw(rows, range, this.data?.view.kind === 'latest' && range.to === rows.length)
    })
  }
  reportAccountWindow(rows, from, to) {
    if (!this.settings.accountMarks) return
    const previous = this.reportedAccountWindow
    if (
      previous?.version === this.key &&
      previous.times.length === to - from &&
      previous.times.every((time, i) => rows[from + i].timestamp === time)
    )
      return
    const times = rows.slice(from, to).map((row) => row.timestamp)
    this.reportedAccountWindow = { version: this.key, times }
    this.notify({ kind: 'accountWindow', version: this.key, times })
  }
  keepsHorizontalFit() {
    const view = this.data?.view
    return this.activity === this.initialActivity &&
      (view?.kind === 'range' || (view?.kind === 'point' && Number.isInteger(view.pointPercent)))
  }
  fitLastPriceLabel(first, last) {
    const width = this.chart.getSize(main, 'yAxis')?.width
    const ctx = this.chart.getDom?.(main, 'yAxis')?.querySelector('canvas')?.getContext('2d')
    if (!width || !ctx) return
    const styles = this.chart.getStyles()
    const badge = styles.candle.priceMark.last.text
    const label = this.settings.scale === 'percentage'
      ? num((last.close / first.close - 1) * 100, 2) + '%'
      : num(last.close, this.priceDigits)
    ctx.save()
    ctx.font = badge.weight + ' ' + badge.size + 'px ' + badge.family
    const required = Math.ceil(ctx.measureText(label).width) + badge.paddingLeft + badge.paddingRight + 1
    ctx.restore()
    // Compact integer ticks can be narrower than a grouped price with decimals.
    // Preserve automatic sizing of the indicator panes and add only the missing space.
    const current = styles.yAxis.tickText.marginEnd
    if (width < required && current < required + tickMargin) {
      const marginEnd = Math.min(required + tickMargin, current + required - width)
      this.chart.setStyles({ yAxis: { tickText: { marginEnd } } })
    }
  }
  reportSoon() {
    this.paintAccountSoon()
    if (this.reportTimer) return
    this.reportTimer = setTimeout(() => {
      this.reportTimer = null
      if (!this.chart) return
      // Indicator values can widen the price axis without resizing the chart host.
      // Refit the requested dates to the actual plot until the user takes control.
      if (this.requestedBarCount) {
        this.fitBarCount()
      } else if (this.keepsHorizontalFit()) {
        const width = this.chart.getSize(main, 'main')?.width
        if (width && width !== this.fittedWidth) this.fit(this.data, false)
      }
      this.applyChartType()
      const rows = this.chart.getDataList(),
        range = this.alignRangeEdge(rows, this.visibleWindow())
      const first = rows[Math.max(0, range.from)],
        last = rows[Math.min(rows.length - 1, range.to - 1)]
      const count = Math.max(0, range.to - range.from)
      if (count) this.warmIndicators(rows, range.from)
      let stats = null
      if (count && first && last) {
        let high = first.high,
          low = first.low,
          volume = 0
        for (let i = range.from; i < range.to; i++) {
          high = Math.max(high, rows[i].high)
          low = Math.min(low, rows[i].low)
          volume += rows[i].volume || 0
        }
        stats = { high, low, volume, change: (last.close / first.open - 1) * 100 }
        if (this.settings.rangeActivity) stats.activity = rangeTradeActivity(rows, range.from, range.to)
      }
      if (this.data) {
        const showLast = this.data.view.kind === 'latest' && range.to === rows.length
        if (showLast && count) this.fitLastPriceLabel(first, last)
        const extremes = count > 1 && !!stats
        // On an inverted axis the low occupies the space below the main indicator legend.
        const clearOfLegend = value => this.settings.main === 'NONE' ||
          this.chart.convertToPixel({ value }, { paneId: main }).y >= 28
        const showLow = extremes && (!this.settings.reverse || clearOfLegend(stats.low))
        const showHigh = extremes && stats.high !== stats.low && (this.settings.reverse || clearOfLegend(stats.high))
        if (this.showLastPrice !== showLast || this.showHigh !== showHigh || this.showLow !== showLow) {
          this.showLastPrice = showLast
          this.showHigh = showHigh
          this.showLow = showLow
          this.chart.setStyles({ candle: { priceMark: {
            last: { show: showLast }, high: { show: showHigh }, low: { show: showLow }
          } } })
        }
      }
      const lockedIndex = this.inspectedTime != null ? candleIndexAt(rows, this.inspectedTime) : -1
      this.referenceLayer?.draw(rows,range)
      const selected = rows[lockedIndex]?.timestamp === this.inspectedTime ? rows[lockedIndex] : null
      const anchorX = this.settings.anchor === 'candle' ? this.selectedX() : null
      const pixel =
        selected &&
        this.chart.convertToPixel({ dataIndex: lockedIndex, value: selected.close }, { paneId: main })
      const size = pixel && this.chart.getSize(main, 'main')
      const onPlot = pixel && pixel.x >= 0 && pixel.x < size.width
      const guideX = selected ? (onPlot ? pixel.x : null) : anchorX
      if (this.anchorGuide) {
        this.anchorGuide.style.display = guideX == null ? 'none' : 'block'
        if (guideX != null) this.anchorGuide.style.left = guideX + 'px'
        this.priceGuide.style.display = onPlot && pixel.y >= 0 && pixel.y < size.height ? 'block' : 'none'
        if (onPlot) this.priceGuide.style.top = pixel.y + 'px'
      }
      const inspection = selected
        ? {
            row: values(selected),
            previous: lockedIndex > 0 || (this.data.remote && this.earliest !== selected.timestamp),
            next:
              lockedIndex + 1 < rows.length ||
              (this.data.remote &&
                this.data.view.kind !== 'latest' &&
                nextBucket(selected.timestamp, this.data.frame) <= Date.now() &&
                this.noNextTime !== selected.timestamp)
          }
        : null
      const plotWidth = Math.floor(this.chart.getSize(main, 'main').width)
      const firstX = count && plotWidth>0 ? this.chart.convertToPixel?.({dataIndex:range.from},{paneId:main})?.x : null
      const msg = {
        kind: 'view',
        version: this.key,
        autoArea: this.autoArea,
        clockAnchor: this.data?.remote && this.data.view.kind === 'latest' && count && range.to === rows.length
          ? this.countdownAnchor(last) : null,
        inspection,
        ruler: this.drawings?.rulerId && this.data
          ? readRuler(this.chart.getOverlayById(this.drawings.rulerId), rows, this.data.frame, this.priceDigits)
          : null,
        priceDigits: this.priceDigits,
        plotWidth,
        barCapacity: Math.round(plotWidth / this.chart.getBarSpace()),
        firstFraction: Number.isFinite(firstX) ? firstX/plotWidth : null,
        from: count ? first.timestamp : 0,
        to: count ? last.timestamp : 0,
        count,
        stats,
        center: count ? rows[range.from + Math.floor((count - 1) / 2)].timestamp : null,
        atLatest: range.to === rows.length,
        anchorTime: anchorX === null ? null : this.anchorTime,
        last: count && last ? values(last) : null
      }
      this.reportAccountWindow(rows, range.from, range.to)
      this.paintAccountSoon()
      const report = JSON.stringify(msg)
      if (report !== this.lastReport) {
        this.lastReport = report
        this.notify(msg)
      }
    }, 70)
  }
  focus(row) {
    if (this.inspectedTime != null && row?.timestamp !== this.inspectedTime) return
    this.pendingFocus = row && Number.isFinite(row.timestamp) ? values(row) : null
    if (this.focusTimer) return
    this.focusTimer = setTimeout(() => {
      this.focusTimer = null
      if (this.chart) this.notify({ kind: 'focus', version: this.key, row: this.pendingFocus })
    }, 45)
  }
  inspect(row, reveal = false) {
    const time = row?.timestamp ?? null
    if ((this.inspectedTime != null) !== (time != null))
      this.chart.setStyles({ crosshair: { show: time == null } })
    this.inspectedTime = time
    if (row) {
      this.anchorTime = time
      if (reveal) {
        const i = candleIndexAt(this.chart.getDataList(), time)
        const { from, to } = this.visibleWindow()
        if (i < from || i >= to) this.chart.scrollToDataIndex(i + Math.floor((to - from) / 2))
      }
    }
    this.focus(row)
    this.reportSoon()
  }
  inspectNeighbour(row) {
    const { view, frame } = this.data
    if (
      view.kind === 'range' &&
      (row.timestamp > view.end || nextBucket(row.timestamp, frame) <= view.start)
    ) {
      this.notify({ kind: 'inspectLocate', version: this.key, time: row.timestamp })
    } else this.inspect(row, true)
  }
  inspectStep(direction) {
    if (this.inspectedTime == null || ![-1, 1].includes(direction)) return
    const list = this.chart.getDataList()
    const index = candleIndexAt(list, this.inspectedTime)
    if (index < 0 || list[index].timestamp !== this.inspectedTime) return
    if (list[index + direction]) this.inspectNeighbour(list[index + direction])
    else if (this.data.remote && (direction < 0 || this.data.view.kind !== 'latest'))
      this.notify({ kind: 'inspectEdge', version: this.key, time: this.inspectedTime, direction })
  }
  setPriceZoom(factor) {
    this.zoomY = clamp(factor, 0.35, 5)
    const gap = (1.28 / this.zoomY - 1) / 2
    // Large gaps are specified in pixels by the chart API, smaller gaps are fractions of pane height.
    const value = gap >= 1 ? gap * (this.chart.getSize(main)?.height || 200) : gap
    this.chart.setStyles({ yAxis: { type: this.settings.scale } })
    this.chart.setPaneOptions({ id: main, gap: { top: value, bottom: value } })
    this.reportSoon()
  }
  selectedX() {
    if (!this.anchorTime) return null
    const list = this.chart.getDataList()
    if (
      !list.length ||
      this.anchorTime < list[0].timestamp ||
      this.anchorTime > list[list.length - 1].timestamp
    )
      return null
    const x = this.chart.convertToPixel({ timestamp: this.anchorTime }, { paneId: main }).x
    const width = this.chart.getSize(main, 'main')?.width || 0
    return x >= 0 && x < width ? x : null
  }
  zoomX() {
    const width = this.chart.getSize(main, 'main')?.width || 0
    if (this.settings.anchor === 'candle') {
      const selected = this.selectedX()
      if (selected !== null) return selected
    }
    const { from, to } = this.visibleWindow()
    const ratio = this.settings.anchor === 'ratio' && Number.isInteger(this.settings.anchorPercent)
      ? width * clamp(this.settings.anchorPercent, 0, 100) / 100 : null
    if (from >= to) return ratio ?? width / 2
    const x = (index) => clamp(this.chart.convertToPixel({ dataIndex: index }, { paneId: main }).x, 0, width)
    if (this.settings.anchor === 'left') return x(from)
    if (this.settings.anchor === 'right') return x(to - 1)
    const first = x(from),
      last = x(to - 1),
      center = width / 2
    if (ratio !== null) return clamp(ratio, first, last)
    if (center >= first && center <= last) return center
    // A new market can have fewer observations than the viewport. Zooming an
    // empty midpoint must not push its newest candle off the screen.
    if (this.data?.view.kind === 'latest' && to === this.chart.getDataList().length) return last
    return (first + last) / 2
  }
  zoomTo(target, x = this.zoomX()) {
    const current = this.chart.getBarSpace()
    if (current > 0) this.chart.zoomAtCoordinate(clamp(target, 1, 48) / current, { x, y: 0 })
  }
  fitBarCount() {
    const width = this.chart.getSize(main, 'main')?.width
    if (!width || !this.requestedBarCount) return
    const spacing = clamp(width / this.requestedBarCount, 1, 48)
    if (Math.abs(spacing - this.chart.getBarSpace()) < 0.000001) return
    // Axis labels can change the plot width immediately after zooming.
    // Keep the selected density and its anchor until the next manual horizontal zoom.
    this.fittingBarCount = true
    try {
      this.zoomTo(spacing)
    } finally {
      this.fittingBarCount = false
    }
  }
  pickAnchor(pane) {
    if (!pane) return
    this.orderDrag = new OrderLineDrag(pane, this)
    this.stops.push(() => this.orderDrag.destroy())
    const guide = document.createElement('div')
    guide.setAttribute('aria-hidden', 'true')
    guide.className = 'kline-anchor-guide'
    Object.assign(guide.style, {
      position: 'absolute',
      top: '0',
      bottom: '0',
      borderLeft: '1px dashed #96751b',
      zIndex: '3',
      pointerEvents: 'none',
      display: 'none'
    })
    pane.appendChild(guide)
    this.anchorGuide = guide
    const priceGuide = document.createElement('div')
    priceGuide.className = 'kline-inspection-price'
    priceGuide.setAttribute('aria-hidden', 'true')
    Object.assign(priceGuide.style, {
      position: 'absolute',
      left: '0',
      right: '0',
      borderTop: '1px dashed #96751b',
      pointerEvents: 'none',
      zIndex: '3',
      display: 'none'
    })
    pane.appendChild(priceGuide)
    this.priceGuide = priceGuide
    this.stops.push(() => priceGuide.remove())
    let press = null
    const start = (e) => {
      press =
        e.isPrimary && e.button === 0 && !this.removePicker
          ? { id: e.pointerId, x: e.clientX, y: e.clientY }
          : null
    }
    const move = (e) => {
      if (press && Math.hypot(e.clientX - press.x, e.clientY - press.y) > 8) press = null
    }
    const end = (e) => {
      if (press?.id !== e.pointerId) return
      move(e)
      if (!press) return
      press = null
      const box = pane.getBoundingClientRect(),
        x = e.clientX - box.left
      const choosingOrder = this.settings.orderPicker, choosingAlert = this.settings.alertPicker, choosingCondition = this.settings.conditionPicker
      if (choosingOrder || choosingAlert || choosingCondition || (this.settings.exitPicker && this.settings.positionLines)) {
        const y = e.clientY - box.top
        if (x >= 0 && y >= 0 && x < box.width && y < box.height) {
          const { value, dataIndex } = this.chart.convertFromPixel({ x, y }, { paneId: main })
          const time = this.chart.getDataList()[dataIndex]?.timestamp
          if (Number.isFinite(value) && value >= (choosingAlert ? 0.000000005 : 0.005) && value <= 1e9 && (!choosingOrder || Number.isSafeInteger(time)))
            this.notify({
              kind: choosingCondition ? 'conditionPrice' : choosingAlert ? 'alertPrice' : choosingOrder ? 'orderPrice' : 'exitPrice',
              version: this.key,
              pickId: choosingCondition || choosingAlert || choosingOrder || this.settings.exitPicker,
              time,
              price: choosingOrder || choosingAlert ? String(value) : value.toFixed(2)
            })
        }
        return
      }
      const hit = this.accountLayer?.hit(x, e.clientY - box.top)
      if (
        hit &&
        (hit.kind === 'positionRisk' ? this.settings.positionLines : this.settings.accountMarks) &&
        !this.removePicker
      ) {
        if (hit.kind === 'ownFill') {
          const rows = this.chart.getDataList(),
            row = rows[candleIndexAt(rows, hit.time)]
          if (row?.timestamp === hit.time) this.inspect(row)
        }
        this.notify({
          kind: hit.kind,
          side: hit.side,
          time: hit.time,
          price: hit.price,
          version: this.key
        })
        return
      }
      const { dataIndex } = this.chart.convertFromPixel({ x }, { paneId: main })
      const row = this.chart.getDataList()[dataIndex]
      if (row && this.inspectedTime != null) this.inspect(row)
      else if (row) {
        this.anchorTime = row.timestamp
        this.focus(row)
        this.reportSoon()
      }
    }
    const cancel = () => {
      press = null
    }
    for (const [event, fn] of [
      ['pointerdown', start],
      ['pointermove', move],
      ['pointerup', end],
      ['pointercancel', cancel]
    ]) {
      pane.addEventListener(event, fn, true)
      this.stops.push(() => pane.removeEventListener(event, fn, true))
    }
    this.stops.push(() => guide.remove())
  }
  axisDrag(el, axis) {
    if (!el) return
    el.style.touchAction = 'none'
    el.style.cursor = axis === 'y' ? 'ns-resize' : 'ew-resize'
    let at = null,
      initial = 1,
      anchorX = 0
    const value = (e) => (axis === 'y' ? e.clientY : e.clientX)
    const down = (e) => {
      if (e.button !== 0 || !this.chart) return
      at = value(e)
      initial = axis === 'y' ? this.zoomY : this.chart.getBarSpace()
      if (axis === 'x') anchorX = this.zoomX()
      el.setPointerCapture?.(e.pointerId)
      e.preventDefault()
      e.stopPropagation()
    }
    const move = (e) => {
      if (at == null || !this.chart) return
      const factor = Math.exp(clamp((value(e) - at) * (axis === 'y' ? -0.012 : 0.012), -2, 2))
      if (axis === 'y') this.setPriceZoom(initial * factor)
      else this.zoomTo(initial * factor, anchorX)
      e.preventDefault()
      e.stopPropagation()
    }
    const end = () => {
      at = null
    }
    const reset = (e) => {
      if (axis === 'y' && this.chart) {
        this.setPriceZoom(1)
        e.preventDefault()
      }
    }
    for (const [event, fn] of [
      ['pointerdown', down],
      ['pointermove', move],
      ['pointerup', end],
      ['pointercancel', end],
      ['dblclick', reset]
    ]) {
      el.addEventListener(event, fn)
      this.stops.push(() => el.removeEventListener(event, fn))
    }
  }
  endPick() {
    this.removePicker?.()
    this.removePicker = null
  }
  beginPick(name) {
    this.endPick()
    const pane = this.chart.getDom(main, 'main')
    if (!pane) return
    const layer = document.createElement('canvas')
    layer.className = 'kline-drawing-layer'
    Object.assign(layer.style, {
      position: 'absolute',
      inset: '0',
      width: '100%',
      height: '100%',
      zIndex: '9',
      cursor: 'crosshair',
      touchAction: 'none'
    })
    pane.appendChild(layer)
    // The chart has its own touch recognizer in addition to these pointer events.
    // A drawing gesture belongs to this layer until its final touch has ended.
    for (const type of ['touchstart', 'touchmove', 'touchend', 'touchcancel']) {
      layer.addEventListener(type, e => e.stopPropagation(), { passive: true })
    }
    const points = []
    const count = anchorCount(name)
    let drawingPointer = null
    const coordinates = (e) => {
      const r = layer.getBoundingClientRect()
      return { x: e.clientX - r.left, y: e.clientY - r.top }
    }
    const paint = (hover) => {
      const w = layer.clientWidth,
        h = layer.clientHeight,
        ratio = window.devicePixelRatio || 1
      layer.width = Math.round(w * ratio)
      layer.height = Math.round(h * ratio)
      const ctx = layer.getContext('2d')
      ctx.scale(ratio, ratio)
      ctx.strokeStyle = '#9a741c'
      ctx.fillStyle = '#9a741c'
      const placed = points.map((pt) => this.chart.convertToPixel(pt, { paneId: main })),
        point = hover && drawingAnchor(this.chart, hover, this.settings.magnet),
        target = point ? this.chart.convertToPixel(point, {paneId:main}) : null,
        path = target ? [...placed, target] : placed
      if (name === 'horizontalRayLine' && path.length === 2) path[1] = {...path[1], y:path[0].y}
      ctx.setLineDash([4, 3])
      ctx.beginPath()
      path.forEach((p, i) => {
        if (i === 0) ctx.moveTo(p.x, p.y)
        else ctx.lineTo(p.x, p.y)
      })
      ctx.stroke()
      if (target) {
        const tip = path[path.length - 1]
        ctx.setLineDash([])
        ctx.beginPath()
        ctx.arc(tip.x, tip.y, 4, 0, Math.PI * 2)
        ctx.stroke()
      }
      for (const p of placed) {
        ctx.beginPath()
        ctx.arc(p.x, p.y, 3, 0, Math.PI * 2)
        ctx.fill()
      }
    }
    layer.addEventListener('pointerdown', (e) => {
      if (!e.isPrimary || e.button !== 0) {
        drawingPointer = null
        return
      }
      drawingPointer = e.pointerId
      layer.setPointerCapture?.(e.pointerId)
      e.preventDefault()
      e.stopPropagation()
      paint(coordinates(e))
    })
    layer.addEventListener('pointermove', (e) => {
      if (e.isPrimary) paint(coordinates(e))
    })
    layer.addEventListener('pointercancel', () => { drawingPointer = null })
    layer.addEventListener('pointerup', (e) => {
      if (drawingPointer !== e.pointerId) return
      drawingPointer = null
      e.preventDefault()
      e.stopPropagation()
      if (layer.hasPointerCapture?.(e.pointerId)) layer.releasePointerCapture(e.pointerId)
      const point = drawingAnchor(this.chart, coordinates(e), this.settings.magnet)
      if (!point) return
      points.push(point)
      if (points.length < count) {
        paint()
        this.notify({ kind:'drawProgress', version:this.key, placed:points.length, total:count })
        return
      }
      this.endPick()
      this.drawings.add(name, points, this.priceDigits)
      this.notify({kind:'drawn', version:this.key})
    })
    this.removePicker = () => {
      layer.style.pointerEvents = 'none'
      // Android dispatches touchend after pointerup. Keep its target attached for that event.
      requestAnimationFrame(() => layer.remove())
    }
  }
  command(cmd) {
    const c = this.chart
    if (!c || this.lastCommand === cmd.id) return
    this.lastCommand = cmd.id
    this.activity++
    switch (cmd.type) {
      case 'zoom':
        this.requestedBarCount = null
        this.zoomTo(c.getBarSpace() * cmd.factor)
        break
      case 'barCount':
        if (Number.isSafeInteger(cmd.count) && cmd.count > 0) {
          this.requestedBarCount = cmd.count
          this.fitBarCount()
        }
        break
      case 'priceZoom':
        this.setPriceZoom(this.zoomY * cmd.factor)
        break
      case 'auto':
        this.setPriceZoom(1)
        break
      case 'pan':
        c.scrollByDistance(cmd.factor * (c.getSize(main, 'main')?.width || 220) * 0.7)
        break
      case 'rangeEdge': {
        if (this.key !== cmd.version || !this.data?.view.fixedFrame) break
        const width = c.getSize(main, 'main')?.width
        const rows = c.getDataList(), index = candleIndexAt(rows, cmd.time)
        if (!width || rows[index]?.timestamp !== cmd.time) break
        this.rangeEdge = { time:cmd.time, first:cmd.first, version:cmd.version, activity:this.activity }
        const space = c.getBarSpace(), half = Math.min(width / 2, space / 2)
        c.scrollToTimestamp(cmd.time)
        const x = c.convertToPixel({timestamp:cmd.time}, {paneId:main}).x
        c.scrollByDistance((cmd.first ? half : width - half) - x)
        this.alignRangeEdge(rows, this.visibleWindow())
        break
      }
      case 'inspect': {
        const list = c.getDataList(),
          row = list[candleIndexAt(list, cmd.time)]
        if (row && row.timestamp === cmd.time) this.inspect(row)
        break
      }
      case 'inspectEnd':
        this.requestedInspection = null
        this.inspect(null)
        break
      case 'inspectStep':
        this.inspectStep(cmd.direction)
        break
      case 'inspectAdjacent': {
        if (this.key !== cmd.version || this.inspectedTime !== cmd.origin) break
        const rows = c.getDataList(),
          row = rows[candleIndexAt(rows, cmd.time)]
        if (row?.timestamp === cmd.time) this.inspectNeighbour(row)
        else this.notify({ kind: 'inspectLocate', version: this.key, time: cmd.time })
        break
      }
      case 'inspectBoundary':
        if (this.inspectedTime === cmd.time) {
          if (cmd.direction < 0) this.earliest = cmd.time
          else this.noNextTime = cmd.time
        }
        break
      case 'latest':
        this.requestedInspection = null
        this.inspect(null)
        c.scrollToRealTime()
        this.focus(null)
        break
      case 'draw':
        if (this.key === cmd.version && this.drawings && anchorCount(cmd.name)) this.beginPick(cmd.name)
        break
      case 'drawingList':
        if (this.key === cmd.version) this.drawings?.publish()
        break
      case 'drawingChange':
        if (this.key === cmd.version) this.drawings?.change(cmd.drawingId, cmd.action, cmd.value)
        break
      case 'drawingPoint': {
        if (this.key !== cmd.version || !this.drawings) break
        const record = this.drawings.items.find(r => r.id === cmd.drawingId)
        const point = record?.points[cmd.index]
        if (!point || point.timestamp !== cmd.timestamp || point.value !== cmd.value) {
          this.notify({kind:'drawingPoint', version:this.key, request:cmd.id, stale:true})
          break
        }
        const rows = c.getDataList(), row = rows[candleIndexAt(rows, point.timestamp)]
        this.notify({kind:'drawingPoint', version:this.key, request:cmd.id, timestamp:point.timestamp,
          value:point.value, barTime:row && point.timestamp < nextBucket(row.timestamp, this.data.frame) ? row.timestamp : null})
        break
      }
      case 'undo':
        if (this.key !== cmd.version) break
        if (this.removePicker) this.endPick()
        else this.drawings?.undo()
        this.notify({kind:'drawn', version:this.key})
        break
      case 'clear':
        if (this.key !== cmd.version) break
        this.endPick()
        this.drawings?.clear()
        this.notify({kind:'drawn', version:this.key})
        break
      case 'fit':
        this.requestedBarCount = null
        if (this.data) this.fit(this.data)
        break
    }
    this.reportSoon()
  }
  destroy() {
    this.drawings?.destroy()
    this.referenceLayer?.destroy()
    this.accountPacket = null
    this.clearAccountLayer()
    this.observer?.disconnect()
    window.removeEventListener('resize', this.resize)
    this.endPick()
    cancelAnimationFrame(this.frame)
    cancelAnimationFrame(this.fitFrame)
    cancelAnimationFrame(this.cursorFrame)
    clearTimeout(this.reportTimer)
    clearTimeout(this.focusTimer)
    this.stops.forEach((off) => off())
    if (this.chart) dispose(this.el)
    this.chart = null
  }
}
