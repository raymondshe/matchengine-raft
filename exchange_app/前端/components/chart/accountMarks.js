import { registerIndicator } from './renderer.js'

// A chart-owned layer uses the same pane and coordinate transform as the candles, including
// logarithmic and percentage scales. It never becomes a saved user drawing.
const paneId = 'candle_pane'
const palette = { buy: '#087b61', sell: '#b53351' }
const riskColors = {
  entry: '#266ca3',
  own: '#ae5417',
  marginCall: '#8a620a',
  marginNotice: '#66449a',
  marginLiquidation: '#b33251',
  paired: '#775399',
  mark: '#475a67',
  takeProfit: '#007760',
  stopLoss: '#b33251',
  trailingStop: '#94471a',
  trailingExtreme: '#276c7b'
}
const rangeStudy = 'EXCHANGE_POSITION_RANGE'
let rangeRegistered = false
function registerPositionRange() {
  if (rangeRegistered) return
  registerIndicator({
    name: rangeStudy,
    shortName: '',
    series: 'price',
    precision: 8,
    visible: false,
    figures: [
      { key: 'floor', type: 'line' },
      { key: 'ceiling', type: 'line' }
    ],
    // Include these values on the actual live candle. The chart applies its own log or
    // percentage transform and releases the range as soon as that candle leaves the plot.
    calc: (data, indicator) => {
      const result = []
      if (data.length)
        result[data.length - 1] = { floor: indicator.calcParams[0], ceiling: indicator.calcParams[1] }
      return result
    }
  })
  rangeRegistered = true
}
export class AccountMarks {
  constructor(chart, redraw) {
    this.chart = chart
    this.redraw = redraw
    this.canvas = document.createElement('canvas')
    this.canvas.className = 'account-chart-layer'
    this.canvas.setAttribute('aria-hidden', 'true')
    Object.assign(this.canvas.style, {
      position: 'absolute',
      inset: '0',
      width: '100%',
      height: '100%',
      pointerEvents: 'none',
      // KLineCharts uses layer 2 for both candle and crosshair canvases.
      // Keep account labels above them when Android recomposites the full-screen pane.
      zIndex: '3'
    })
    chart.getDom(paneId, 'main').appendChild(this.canvas)
    this.ctx = this.canvas.getContext('2d')
    this.hits = []
  }
  set(packet) {
    this.byTime = new Map(packet.markers.map((mark) => [mark.time, mark]))
    this.levels = packet.levels
    this.positions = packet.positions || []
    this.fitPosition = packet.fitPosition
    this.fitOrders = packet.fitOrders
    this.fitExits = packet.fitExits
  }
  fitRisk(latest) {
    let minValue = Infinity,
      maxValue = -Infinity
    const include = (line) => {
      const price = Number(line.price)
      if (Number.isFinite(price) && price > 0) {
        minValue = Math.min(minValue, price)
        maxValue = Math.max(maxValue, price)
      }
    }
    if (latest && this.fitPosition) {
      for (const line of this.positions) {
        if (!this.fitExits || ['takeProfit', 'stopLoss', 'trailingStop', 'trailingExtreme', 'mark'].includes(line.kind)) include(line)
      }
    }
    if (latest && this.fitOrders) for (const level of this.levels) include(level)
    const signature = Number.isFinite(minValue) ? minValue + '/' + maxValue : null
    if ((this.rangeSignature ?? null) === signature) return
    const previous = this.rangeSignature
    this.rangeSignature = signature
    if (!signature) {
      this.chart.removeIndicator(paneId, rangeStudy)
      this.redraw()
      return
    }
    registerPositionRange()
    const config = { name: rangeStudy, calcParams: [minValue, maxValue] }
    if (previous) {
      this.chart.overrideIndicator(config, paneId, this.redraw)
    } else this.chart.createIndicator(config, true, { id: paneId }, this.redraw)
    this.redraw()
  }
  drawPositionLines(point, width, height) {
    const ctx = this.ctx
    const lines = this.positions
      .map((l) => ({ ...l, y: point(Number(l.price)).y }))
      .filter((l) => Number.isFinite(l.y) && l.y >= 0 && l.y < height)
      .sort((a, b) => a.y - b.y)
    if (!lines.length) return
    ctx.font = '600 10px sans-serif'
    ctx.lineWidth = 1
    // Leave the top-left indicator legend readable when a high is close to the top edge.
    const topInset = Math.min(23, Math.max(0, height - 17 * lines.length))
    let last = topInset
    for (const l of lines) {
      ctx.strokeStyle = riskColors[l.kind]
      ctx.setLineDash(l.kind === 'entry' ? [6, 3] : [2, 3])
      ctx.beginPath()
      ctx.moveTo(0, l.y)
      ctx.lineTo(width, l.y)
      ctx.stroke()
      l.top = Math.max(last, Math.min(height - 16, l.y - 8))
      last = l.top + 17
    }
    let bottom = height
    for (let i = lines.length - 1; i >= 0; i--) {
      lines[i].top = Math.min(lines[i].top, bottom - 16)
      bottom = lines[i].top - 1
    }
    ctx.setLineDash([])
    ctx.textAlign = 'left'
    ctx.textBaseline = 'middle'
    for (const l of lines) {
      if (l.top < 0) continue
      const label = l.label + ' ' + l.price,
        left = 8,
        w = Math.ceil(ctx.measureText(label).width) + 10
      if (width < left + w + 8) continue
      ctx.strokeStyle = riskColors[l.kind]
      ctx.beginPath()
      ctx.moveTo(0, l.y)
      ctx.lineTo(left, l.top + 8)
      ctx.stroke()
      ctx.fillStyle = '#ffffff'
      ctx.fillRect(left, l.top, w, 16)
      ctx.strokeRect(left + 0.5, l.top + 0.5, w - 1, 15)
      ctx.fillStyle = riskColors[l.kind]
      ctx.fillText(label, left + 5, l.top + 8.5)
      this.hits.push({ left, right: left + w, top: l.top, bottom: l.top + 16, kind: 'positionRisk' })
    }
  }
  draw(rows, { from, to }, latest) {
    const { ctx, canvas, chart } = this
    this.fitRisk(latest && rows.length > 0)
    const { width, height } = chart.getSize(paneId, 'main')
    if (!ctx || !width || !height) return
    const ratio = Math.min(window.devicePixelRatio || 1, 3)
    const w = Math.round(width * ratio),
      h = Math.round(height * ratio)
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w
      canvas.height = h
    }
    ctx.setTransform(w / width, 0, 0, h / height, 0, 0)
    ctx.clearRect(0, 0, width, height)
    this.hits = []
    if (!rows.length || from >= to) return
    const point = (dataIndex, value) => chart.convertToPixel({ dataIndex, value }, { paneId })
    const orderLabels = []
    if (latest) {
      this.drawPositionLines((value) => point(to - 1, value), width, height)
      ctx.font = '600 10px sans-serif'
      ctx.lineWidth = 1
      for (const level of this.levels) {
        const { y } = point(to - 1, Number(level.price))
        if (!Number.isFinite(y) || y < 0 || y >= height) continue
        const color = palette[level.side]
        ctx.strokeStyle = color
        ctx.setLineDash([4, 4])
        ctx.beginPath()
        ctx.moveTo(0, y)
        ctx.lineTo(width, y)
        ctx.stroke()
        const label =
          (level.side === 'buy' ? '买单 ' : '卖单 ') +
          level.price +
          (level.orders > 1 ? ' ×' + level.orders : '')
        const labelWidth = Math.ceil(ctx.measureText(label).width) + 12
        if (width < labelWidth + 20 || orderLabels.some((n) => Math.abs(n - y) < 17)) continue
        const left = width - labelWidth - 2,
          top = Math.max(0, Math.min(height - 16, y - 8))
        ctx.fillStyle = '#ffffff'
        ctx.fillRect(left, top, labelWidth, 16)
        ctx.setLineDash([])
        ctx.strokeRect(left + 0.5, top + 0.5, labelWidth - 1, 15)
        ctx.fillStyle = color
        ctx.textAlign = 'center'
        ctx.textBaseline = 'middle'
        ctx.fillText(label, left + labelWidth / 2, top + 8)
        orderLabels.push(y)
        this.hits.push({
          left,
          right: left + labelWidth,
          top,
          bottom: top + 16,
          kind: 'ownOrders',
          side: level.side,
          price: level.price
        })
      }
    }
    ctx.setLineDash([])
    const points = { buy: [], sell: [] }
    for (let i = from; i < to; i++) {
      const row = rows[i],
        marker = this.byTime.get(row.timestamp)
      if (!marker) continue
      for (const side of ['buy', 'sell']) {
        if (!marker[side]) continue
        const { x, y } = point(i, side === 'buy' ? row.low : row.high)
        if (Number.isFinite(x) && Number.isFinite(y) && x >= 0 && x < width && y >= 0 && y < height)
          points[side].push({ x, y, time: row.timestamp })
      }
    }
    ctx.font = 'bold 10px sans-serif'
    ctx.textAlign = 'center'
    ctx.textBaseline = 'middle'
    for (const side of ['buy', 'sell']) {
      const items = points[side],
        dir = side === 'buy' ? 1 : -1
      for (let i = 0; i < items.length; i++) {
        const { x, y, time } = items[i]
        const dense = x - (items[i - 1]?.x ?? -Infinity) < 15 || (items[i + 1]?.x ?? Infinity) - x < 15
        const cx = Math.max(4, Math.min(width - 4, x))
        const cy = Math.max(8, Math.min(height - 8, y + dir * (dense ? 6 : 12)))
        ctx.fillStyle = palette[side]
        ctx.beginPath()
        if (dense) {
          ctx.moveTo(cx, cy - dir * 4)
          ctx.lineTo(cx + 3.5, cy + dir * 3)
          ctx.lineTo(cx - 3.5, cy + dir * 3)
          ctx.closePath()
          ctx.fill()
        } else {
          ctx.moveTo(cx, cy - dir * 11)
          ctx.lineTo(cx + 3.4, cy - dir * 5)
          ctx.lineTo(cx - 3.4, cy - dir * 5)
          ctx.closePath()
          ctx.fill()
          ctx.beginPath()
          ctx.arc(cx, cy, 7.1, 0, Math.PI * 2)
          ctx.fill()
          ctx.fillStyle = '#ffffff'
          ctx.fillText(side === 'buy' ? 'B' : 'S', cx, cy + 0.5)
        }
        const radius = dense ? 5 : 9
        this.hits.push({
          left: cx - radius,
          right: cx + radius,
          top: cy - radius,
          bottom: cy + radius,
          kind: 'ownFill',
          time,
          side
        })
      }
    }
  }
  hit(x, y) {
    let nearest = null,
      distance = Infinity
    for (const item of this.hits) {
      if (x < item.left - 2 || x > item.right + 2 || y < item.top - 2 || y > item.bottom + 2) continue
      const d = Math.hypot(x - (item.left + item.right) / 2, y - (item.top + item.bottom) / 2)
      if (d < distance) {
        nearest = item
        distance = d
      }
    }
    return nearest
  }
  destroy() {
    if (this.rangeSignature) {
      this.chart.removeIndicator(paneId, rangeStudy)
      this.rangeSignature = null
    }
    this.canvas.remove()
    this.hits = []
  }
}
