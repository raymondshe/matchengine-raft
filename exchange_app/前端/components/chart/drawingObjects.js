import { rangeRuler } from '../../utils/chart.js'
import {
  decodeDrawings,
  drawingAnchor,
  drawingRecord,
  mergeDrawings,
  newDrawingId
} from '../../utils/chartDrawings.js'

const localChange = 'exchange-chart-drawings-changed'
const identical = (a, b) => JSON.stringify(a) === JSON.stringify(b)

export class DrawingObjects {
  constructor(chart, mode, redraw, report) {
    this.chart = chart
    this.mode = mode
    this.redraw = redraw
    this.report = report
    this.items = []
    this.saved = []
    this.ids = []
    this.rulerId = null
    this.error = ''
    this.changed = (event) => {
      const key = event.type === 'storage' ? event.key : event.detail?.key
      if (!this.key || this.dragging || event.detail?.sender === this) return
      if (key === this.key || (event.type === 'storage' && key === null)) this.reload()
    }
    window.addEventListener('storage', this.changed)
    window.addEventListener(localChange, this.changed)
  }
  destroy() {
    window.removeEventListener('storage', this.changed)
    window.removeEventListener(localChange, this.changed)
  }
  open(key) {
    if (this.key === key) return
    for (const id of this.ids) this.chart.removeOverlay({ id })
    this.ids = []
    this.items = []
    this.saved = []
    this.rulerId = null
    this.dragging = false
    this.key = key
    this.reload()
  }
  reload() {
    try {
      const records = decodeDrawings(localStorage.getItem(this.key))
      this.saved = records
      this.apply(records)
      this.error = ''
    } catch {
      this.error = '无法读取本机画线，请检查浏览器或设备存储'
    }
    this.publish()
  }
  publish() {
    this.report(this.items, this.error)
    this.redraw()
  }
  selectRuler(id) {
    if (this.chart.getOverlayById(id)?.name === rangeRuler) {
      this.rulerId = id
      this.redraw()
    }
    return false
  }
  move(event) {
    const { overlay, figureKey, figureIndex } = event
    this.selectRuler(overlay.id)
    if (overlay.lock || this.mode() === 'normal' || figureKey !== 'overlay_figure_point_' + figureIndex)
      return false
    const anchor = drawingAnchor(this.chart, event, this.mode())
    if (!anchor || !overlay.points[figureIndex]) return true
    const points = overlay.points.map(({ timestamp, value }) => ({ timestamp, value }))
    points[figureIndex] = anchor
    if (overlay.name === 'horizontalRayLine')
      points.forEach((p) => {
        p.value = anchor.value
      })
    this.chart.overrideOverlay({ id: overlay.id, points })
    return true
  }
  attach(record) {
    const { id, name, points, lock, visible, digits } = record
    return this.chart.createOverlay({
      id,
      name,
      points: points.map((p) => ({ ...p })),
      lock,
      visible,
      ...(name === rangeRuler && {
        extendData: { digits },
        onClick: () => this.selectRuler(id),
        onSelected: () => this.selectRuler(id)
      }),
      onPressedMoveStart: () => {
        this.dragging = true
        return false
      },
      onPressedMoving: (event) => this.move(event),
      onPressedMoveEnd: () => {
        this.dragging = false
        const next = drawingRecord(this.chart.getOverlayById(id))
        if (next) this.commit(this.items.map((r) => (r.id === id ? next : r)))
        return false
      },
      onRightClick: () => {
        this.change(id, 'delete')
        return true
      }
    })
  }
  apply(records) {
    const keep = new Set(records.map((r) => r.id))
    for (const id of this.ids) if (!keep.has(id)) this.chart.removeOverlay({ id })
    const active = []
    for (const r of records) {
      const o = this.chart.getOverlayById(r.id)
      if (!o) {
        if (!this.attach(r)) continue
      } else if (!identical(drawingRecord(o), r)) {
        this.chart.overrideOverlay({
          id: r.id,
          points: r.points.map((p) => ({ ...p })),
          lock: r.lock,
          visible: r.visible,
          ...(r.name === rangeRuler && { extendData: { digits: r.digits } })
        })
      }
      active.push(r)
    }
    this.items = active
    this.ids = active.map((r) => r.id)
    if (!active.some((r) => r.id === this.rulerId && r.visible)) {
      this.rulerId =
        active
          .slice()
          .reverse()
          .find((r) => r.name === rangeRuler && r.visible)?.id || null
    }
  }
  commit(next) {
    let records = next
    try {
      const latest = decodeDrawings(localStorage.getItem(this.key))
      records = mergeDrawings(this.saved, next, latest)
      localStorage.setItem(this.key, JSON.stringify(records))
      this.saved = records
      this.error = ''
    } catch {
      this.error = '本机存储不可用，当前画线仅保留在此图表'
    }
    this.apply(records)
    this.publish()
    if (!this.error)
      window.dispatchEvent(new CustomEvent(localChange, { detail: { key: this.key, sender: this } }))
  }
  add(name, points, digits) {
    const item = drawingRecord({ id: newDrawingId(), name, points, digits })
    if (!item) return false
    if (name === rangeRuler) this.rulerId = item.id
    this.commit([...this.items, item])
    return true
  }
  change(id, action, value) {
    const item = this.items.find((r) => r.id === id)
    if (!item) return
    if (action === 'delete' && !item.lock) this.commit(this.items.filter((r) => r !== item))
    else if (
      ['lock', 'visible'].includes(action) &&
      typeof value === 'boolean' &&
      item[action] !== value
    ) {
      this.commit(this.items.map((r) => (r === item ? { ...r, [action]: value } : r)))
    }
  }
  undo() {
    const last = this.items
      .slice()
      .reverse()
      .find((r) => !r.lock)
    if (last) this.change(last.id, 'delete')
  }
  clear() {
    this.commit(this.items.filter((r) => r.lock))
  }
}
