// Handle gestures only on a user's working-order label. All other pointer events stay with KLineCharts.
export class OrderLineDrag {
  constructor(pane, viewport) {
    this.pane = pane
    this.view = viewport
    this.guide = document.createElement('div')
    this.guide.className = 'kline-amend-guide'
    this.guide.setAttribute('aria-hidden', 'true')
    Object.assign(this.guide.style, {
      display: 'none',
      position: 'absolute',
      left: '0',
      right: '0',
      borderTop: '1px dashed',
      zIndex: '4',
      pointerEvents: 'none',
      textAlign: 'right'
    })
    this.label = document.createElement('span')
    Object.assign(this.label.style, {
      position: 'relative',
      top: '-10px',
      right: '4px',
      border: '1px solid',
      borderRadius: '3px',
      background: '#fff',
      padding: '1px 5px',
      font: '600 11px sans-serif'
    })
    this.guide.appendChild(this.label)
    pane.appendChild(this.guide)
    this.handlers = {
      pointerdown: (e) => this.start(e),
      pointermove: (e) => this.move(e),
      pointerup: (e) => this.end(e),
      pointercancel: () => this.cancel(),
      lostpointercapture: () => this.cancel(),
      touchstart: (e) => this.touch(e),
      touchmove: (e) => this.touch(e),
      touchend: (e) => this.touch(e)
    }
    for (const [name, fn] of Object.entries(this.handlers))
      pane.addEventListener(name, fn, { capture: true, passive: false })
  }
  available() {
    const v = this.view
    return (
      v.settings.accountMarks &&
      !v.removePicker &&
      !v.settings.exitPicker &&
      !v.settings.orderPicker &&
      !v.settings.alertPicker &&
      v.data?.view.kind === 'latest' &&
      v.accountPacket?.version === v.key &&
      v.accountLayer?.packet?.orderEpoch === v.accountPacket?.orderEpoch &&
      v.visibleWindow().to === v.chart.getDataList().length
    )
  }
  absorb(e) {
    if (e.cancelable) e.preventDefault()
    e.stopImmediatePropagation()
  }
  touch(e) {
    if (!this.drag) return
    if (e.touches.length > 1) {
      this.cancel()
      return
    }
    this.absorb(e)
  }
  start(e) {
    if (this.drag && !e.isPrimary) {
      this.cancel()
      return
    }
    if (!e.isPrimary || e.button !== 0 || !this.available()) return
    const box = this.pane.getBoundingClientRect(),
      hit = this.view.accountLayer?.hit(e.clientX - box.left, e.clientY - box.top)
    if (hit?.kind !== 'ownOrders') return
    const chart=this.view.chart
    const lineY=chart.convertToPixel({dataIndex:chart.getDataList().length-1,value:Number(hit.price)}, {paneId:'candle_pane'}).y
    if (!Number.isFinite(lineY)) return
    this.absorb(e)
    this.drag = {
      pointer: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      offsetY:e.clientY-box.top-lineY,
      side: hit.side,
      price: hit.price,
      epoch: this.view.accountPacket.orderEpoch,
      version: this.view.key,
      moved: false
    }
    this.pane.setPointerCapture?.(e.pointerId)
  }
  target(e) {
    const b = this.pane.getBoundingClientRect(),
      x = e.clientX - b.left,
      y = e.clientY - b.top - this.drag.offsetY
    if (x < 0 || y < 0 || x >= b.width || y >= b.height) return null
    const value = this.view.chart.convertFromPixel({ x, y }, { paneId: 'candle_pane' }).value
    return Number.isFinite(value) && value >= 0.005 && value <= 1e9 ? { price: value.toFixed(2), y } : null
  }
  move(e) {
    const d = this.drag
    if (!d || d.pointer !== e.pointerId) return
    this.absorb(e)
    if (
      !this.available() ||
      this.view.accountPacket.orderEpoch !== d.epoch ||
      this.view.key !== d.version
    ) {
      this.cancel()
      return
    }
    const dy = Math.abs(e.clientY - d.startY),
      dx = Math.abs(e.clientX - d.startX)
    if (!d.moved && dx > 12 && dx > dy * 2) {
      this.cancel()
      return
    }
    if (!d.moved && dy < 6) return
    d.moved = true
    const point = this.target(e)
    if (!point) {
      this.guide.style.display = 'none'
      return
    }
    this.guide.style.display = 'block'
    this.guide.style.top = point.y + 'px'
    this.guide.style.color = d.side === 'buy' ? '#087b61' : '#b53351'
    this.label.textContent = '拟改价 ' + point.price
  }
  end(e) {
    const d = this.drag
    if (!d || d.pointer !== e.pointerId) return
    this.move(e)
    if (this.drag !== d) return
    const target = this.target(e)
    this.cancel()
    if (!target) return
    this.view.notify({
      kind: d.moved ? 'amendLevel' : 'ownOrders',
      version: d.version,
      epoch: d.epoch,
      side: d.side,
      price: d.price,
      picked: d.moved ? target.price : null
    })
  }
  cancel() {
    const old = this.drag
    this.drag = null
    this.guide.style.display = 'none'
    if (old && this.pane.hasPointerCapture?.(old.pointer)) this.pane.releasePointerCapture(old.pointer)
  }
  destroy() {
    this.cancel()
    for (const [name, fn] of Object.entries(this.handlers)) this.pane.removeEventListener(name, fn, true)
    this.guide.remove()
  }
}
