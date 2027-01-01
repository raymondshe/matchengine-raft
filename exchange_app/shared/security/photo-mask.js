// The preview and the JPEG encoder share the same painted pixels. There is no
// upload here, and no unmasked fallback if conversion fails.
export function maskBox(start, end, bounds, width, height) {
  const { left, top } = bounds
  if (
    ![start.x, start.y, end.x, end.y, left, top, bounds.width, bounds.height, width, height].every(
      Number.isFinite
    ) ||
    bounds.width <= 0 ||
    bounds.height <= 0 ||
    width < 1 ||
    height < 1
  )
    return null
  const x = (n) => ((n - left) * width) / bounds.width,
    y = (n) => ((n - top) * height) / bounds.height
  const x1 = Math.max(0, Math.floor(x(Math.min(start.x, end.x))) - 3)
  const y1 = Math.max(0, Math.floor(y(Math.min(start.y, end.y))) - 3)
  const x2 = Math.min(width, Math.ceil(x(Math.max(start.x, end.x))) + 3)
  const y2 = Math.min(height, Math.ceil(y(Math.max(start.y, end.y))) + 3)
  return x1 < x2 && y1 < y2 ? [x1, y1, x2 - x1, y2 - y1] : null
}
export function jpegPayload(url) {
  const head = 'data:image/jpeg;base64,'
  if (typeof url !== 'string' || !url.startsWith(head)) throw Error('无法导出已遮挡图片')
  const b = url.slice(head.length)
  if (b.length > 5592408 || b.length % 4 || !b.startsWith('/9j/') || !/^[A-Za-z0-9+/]+={0,2}$/.test(b))
    throw Error('图片过大或无法导出，请先裁剪')
  return b
}
export function maskEditor(host, src, done, cancel) {
  const root = document.createElement('div')
  root.className = 'mask-editor'
  root.style.cssText =
    'display:flex;flex-direction:column;gap:9px;font-size:13px;line-height:1.5;color:#232b36'
  const hint = document.createElement('div')
  hint.textContent = '拖动框选需要遮挡的区域，可多次框选。'
  const stage = document.createElement('div')
  stage.style.cssText =
    'height:min(49vh,460px);width:100%;display:flex;align-items:center;justify-content:center;overflow:hidden;background:#f2f4f7;border-radius:6px;'
  const row = document.createElement('div')
  row.style.cssText = 'display:flex;align-items:center;justify-content:space-between;gap:6px'
  const cv = document.createElement('canvas')
  cv.className = 'mask-canvas'
  cv.setAttribute('aria-label', '框选要遮挡的区域')
  cv.style.cssText =
    'display:block;touch-action:none;user-select:none;-webkit-user-select:none;cursor:crosshair;max-width:100%;max-height:100%;'
  const picture = new Image()
  const boxes = []
  let drag,
    ready = false,
    closed = false
  function control(label, name, fn) {
    const b = document.createElement('button')
    b.type = 'button'
    b.className = 'mask-' + name
    b.textContent = label
    b.style.cssText =
      'display:block;min-width:60px;border:0;border-radius:6px;font:inherit;color:#242d38;font-weight:600;padding:0 10px;height:39px;cursor:pointer;background:' +
      (name === 'apply' ? '#fcd535' : '#f3f5f8')
    // Applying the result can synchronously detach the editor. Do not bubble a
    // detached DOM target into uni-app's delegated gesture normalizer.
    b.onclick = (event) => {
      event.stopPropagation()
      fn()
    }
    row.appendChild(b)
    return b
  }
  control('取消', 'cancel', cancel)
  const undo = control('撤销', 'undo', () => {
    if (!drag) {
      boxes.pop()
      paint()
    }
  })
  const apply = control('应用遮挡', 'apply', () => {
    if (!ready || drag || !boxes.length || closed) return
    try {
      paint()
      const url = cv.toDataURL('image/jpeg', 0.92)
      jpegPayload(url)
      done(url)
    } catch {
      hint.textContent = '生成失败，请先裁剪图片后重试。'
    }
  })
  function buttons() {
    for (const b of [undo, apply]) {
      b.disabled = !boxes.length || !!drag || !ready
      b.style.opacity = b.disabled ? '.45' : '1'
    }
  }
  function paint(candidate) {
    buttons()
    if (!ready || closed) return
    const ctx = cv.getContext('2d')
    ctx.fillStyle = '#fff'
    ctx.fillRect(0, 0, cv.width, cv.height)
    ctx.drawImage(picture, 0, 0, cv.width, cv.height)
    ctx.fillStyle = '#14171b'
    for (const box of boxes) ctx.fillRect(...box)
    if (candidate) ctx.fillRect(...candidate)
    hint.textContent = boxes.length
      ? '已遮挡 ' + boxes.length + ' 处，可继续框选。'
      : '拖动框选需要遮挡的区域，可多次框选。'
  }
  function resize() {
    if (!ready) return
    const scale = Math.min(stage.clientWidth / cv.width, stage.clientHeight / cv.height, 2)
    cv.style.width = Math.max(1, Math.floor(cv.width * scale)) + 'px'
    cv.style.height = Math.max(1, Math.floor(cv.height * scale)) + 'px'
  }
  const point = (e) => ({ x: e.clientX, y: e.clientY })
  const box = (e) => maskBox(drag.start, point(e), cv.getBoundingClientRect(), cv.width, cv.height)
  cv.onpointerdown = (e) => {
    if (!ready || drag || e.button !== 0) return
    if (boxes.length >= 40) {
      hint.textContent = '最多遮挡 40 处，请先撤销。'
      return
    }
    e.preventDefault()
    cv.setPointerCapture(e.pointerId)
    drag = { id: e.pointerId, start: point(e) }
    buttons()
  }
  cv.onpointermove = (e) => {
    if (drag && drag.id === e.pointerId) paint(box(e))
  }
  cv.onpointerup = (e) => {
    if (!drag || drag.id !== e.pointerId) return
    const rect = box(e)
    drag = null
    if (rect) boxes.push(rect)
    paint()
  }
  cv.onpointercancel = cv.onlostpointercapture = () => {
    if (drag) {
      drag = null
      paint()
    }
  }
  picture.onerror = () => {
    hint.textContent = '图片无法读取，请取消后重选。'
  }
  picture.onload = () => {
    if (closed) return
    const { naturalWidth: w, naturalHeight: h } = picture
    if (!w || !h || w > 8192 || h > 8192 || w * h > 12000000) {
      hint.textContent = '图片尺寸过大，请先裁剪。'
      return
    }
    const scale = Math.min(1, 2400 / Math.max(w, h))
    cv.width = Math.max(1, Math.round(w * scale))
    cv.height = Math.max(1, Math.round(h * scale))
    ready = true
    resize()
    paint()
    cv.dataset.ready = 'true'
  }
  stage.appendChild(cv)
  root.append(hint, stage, row)
  host.appendChild(root)
  buttons()
  if (/^(blob:|data:image\/(?:jpeg|jpg|png);base64,)/i.test(src)) picture.src = src
  else picture.onerror()
  const observer = typeof ResizeObserver === 'function' ? new ResizeObserver(resize) : null
  observer?.observe(stage)
  window.addEventListener('resize', resize)
  return () => {
    closed = true
    picture.onload = picture.onerror = null
    picture.removeAttribute('src')
    window.removeEventListener('resize', resize)
    observer?.disconnect()
    cv.width = cv.height = 0
    root.remove()
  }
}
