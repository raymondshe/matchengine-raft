import { drawingTools, rangeRuler } from './chart.js'

export const drawingModes = [
  ['normal', '自由'],
  ['weak_magnet', '弱吸附'],
  ['strong_magnet', '强吸附']
]
export const magnetDistance = 8
const tools = new Map(drawingTools.map(([name, label, count]) => [name, { label, count }]))
export const drawingLabel = (name) => tools.get(name)?.label || ''
export const anchorCount = (name) => tools.get(name)?.count || 0
const validId = (id) => typeof id === 'string' && /^ink-[a-zA-Z0-9_-]{1,100}$/.test(id)

export function newDrawingId() {
  if (globalThis.crypto?.getRandomValues) {
    const values = globalThis.crypto.getRandomValues(new Uint32Array(4))
    return 'ink-' + Array.from(values, (n) => n.toString(36)).join('-')
  }
  return 'ink-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2)
}

function legacyId(index, item) {
  let hash = 2166136261
  for (const c of JSON.stringify([item.name, item.points])) {
    hash = Math.imul(hash ^ c.charCodeAt(0), 16777619)
  }
  return 'ink-legacy-' + index + '-' + (hash >>> 0).toString(36)
}

export function drawingRecord(raw, fallbackId) {
  const count = anchorCount(raw?.name)
  if (
    !count ||
    !Array.isArray(raw.points) ||
    raw.points.length !== count ||
    !raw.points.every(
      (p) => p && Number.isSafeInteger(p.timestamp) && p.timestamp >= 0 && Number.isFinite(p.value)
    )
  )
    return null
  const id = validId(raw.id) ? raw.id : fallbackId
  if (!validId(id)) return null
  const points = raw.points.map(({ timestamp, value }) => ({ timestamp, value }))
  if (raw.name === 'horizontalRayLine') points[1].value = points[0].value
  const digits = raw.digits ?? raw.extendData?.digits
  return {
    id,
    name: raw.name,
    points,
    lock: raw.lock === true,
    visible: raw.visible !== false,
    ...(raw.name === rangeRuler && Number.isInteger(digits) && digits >= 0 && digits <= 16
      ? { digits }
      : {})
  }
}

export function decodeDrawings(text) {
  const items = JSON.parse(text || '[]')
  if (!Array.isArray(items)) throw Error('本机画线格式无效')
  const result = new Map()
  items.forEach((item, i) => {
    if (!item?.points || !anchorCount(item.name)) return
    const r = drawingRecord(item, validId(item.id) ? item.id : legacyId(i, item))
    if (r && !result.has(r.id)) result.set(r.id, r)
  })
  return [...result.values()]
}

// Two open chart views may edit different drawings before either receives a storage event.
// Apply only the fields changed in this view. A stale view cannot resurrect a removed drawing.
export function mergeDrawings(before, after, latest) {
  const previous = new Map(before.map((r) => [r.id, r]))
  const next = new Map(after.map((r) => [r.id, r]))
  const merged = new Map(latest.map((r) => [r.id, r]))
  for (const r of before) {
    if (!next.has(r.id) && !merged.get(r.id)?.lock) merged.delete(r.id)
  }
  for (const r of after) {
    const old = previous.get(r.id)
    if (!old) {
      if (!merged.has(r.id)) merged.set(r.id, r)
      continue
    }
    const current = merged.get(r.id)
    if (!current) continue
    const copy = { ...current }
    for (const key of ['lock', 'visible', 'points', 'digits']) {
      if (key === 'points' && current.lock) continue
      if (JSON.stringify(old[key]) !== JSON.stringify(r[key])) copy[key] = r[key]
    }
    merged.set(r.id, copy)
  }
  return [...merged.values()]
}

// Compare plotted pixel distances so logarithmic, inverted and percentage axes follow the cursor.
export function drawingAnchor(chart, pixel, mode, paneId = 'candle_pane') {
  const axes = { paneId }
  const p = chart.convertFromPixel(pixel, axes)
  const row = chart.getDataList()[p?.dataIndex]
  if (!row || !Number.isSafeInteger(row.timestamp) || !Number.isFinite(p.value)) return null
  const point = { timestamp: row.timestamp, value: p.value }
  if (mode !== 'weak_magnet' && mode !== 'strong_magnet') return point
  let closest = mode === 'weak_magnet' ? magnetDistance : Infinity
  let value
  for (const field of ['open', 'high', 'low', 'close']) {
    if (!Number.isFinite(row[field])) continue
    const y = chart.convertToPixel({ timestamp: row.timestamp, value: row[field] }, axes)?.y
    const gap = Math.abs(y - pixel.y)
    if (Number.isFinite(gap) && (gap < closest || (gap === closest && value === undefined))) {
      value = row[field]
      closest = gap
    }
  }
  return { ...point, value: value ?? point.value }
}
