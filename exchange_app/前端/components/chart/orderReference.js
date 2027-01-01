import { registerIndicator } from './renderer.js'
import { candleIndexAt } from '../../utils/chart.js'

const pane = 'candle_pane'
const study = 'EXCHANGE_ORDER_REFERENCE'
let registered = false

export function referencePoint(rows, time, price) {
  const i = candleIndexAt(rows, time)
  return i >= 0 && rows[i]?.timestamp === time ? { dataIndex: i, value: Number(price) } : null
}

export class OrderReference {
  constructor(chart, reference, redraw) {
    this.chart = chart
    this.reference = reference
    if (!registered) {
      registerIndicator({
        name: study,
        shortName: '',
        series: 'price',
        visible: false,
        figures: [{ key: 'price', type: 'line' }],
        calc(rows, indicator) {
          const result = []
          const point = referencePoint(rows, ...indicator.calcParams)
          if (point) result[point.dataIndex] = { price: point.value }
          return result
        }
      })
      registered = true
    }
    this.line = document.createElement('div')
    this.line.className = 'kline-order-reference'
    this.line.setAttribute('aria-hidden', 'true')
    Object.assign(this.line.style, {
      position: 'absolute',
      display: 'none',
      left: '0',
      right: '0',
      borderTop: '1px dashed #6952a0',
      pointerEvents: 'none',
      zIndex: '4'
    })
    this.dot = document.createElement('span')
    Object.assign(this.dot.style, {
      position: 'absolute',
      width: '7px',
      height: '7px',
      borderRadius: '50%',
      transform: 'translate(-50%, -50%)',
      background: '#6952a0',
      border: '1px solid white'
    })
    this.label = document.createElement('span')
    Object.assign(this.label.style, {
      position: 'absolute',
      right: '5px',
      background: 'white',
      color: '#5c468b',
      border: '1px solid #8b78ad',
      borderRadius: '3px',
      padding: '1px 4px',
      font: '600 11px sans-serif'
    })
    this.label.textContent = (reference.label || '原取价') + ' ' + reference.price
    this.line.append(this.dot, this.label)
    chart.getDom(pane, 'main').appendChild(this.line)
    chart.createIndicator(
      { name: study, calcParams: [reference.openTime, Number(reference.price)] },
      true,
      { id: pane },
      redraw
    )
  }
  draw(rows, range) {
    const { openTime, price } = this.reference
    const point = referencePoint(rows, openTime, price)
    if (!point || point.dataIndex < range.from || point.dataIndex >= range.to) {
      this.line.style.display = 'none'
      return
    }
    const { x, y } = this.chart.convertToPixel(point, { paneId: pane })
    const { width, height } = this.chart.getSize(pane, 'main')
    if (!(x >= 0 && x < width && y >= 0 && y < height)) {
      this.line.style.display = 'none'
      return
    }
    this.line.style.display = 'block'
    this.line.style.top = y + 'px'
    this.dot.style.left = x + 'px'
    this.label.style.top = y < 15 ? '1px' : '-15px'
  }
  destroy() {
    this.line.remove()
    this.chart.removeIndicator(pane, study)
  }
}
