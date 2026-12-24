import { explicitChartZone, bucketStart, dateInput, duration, HISTORY_PAGE_SIZE, MAX_WINDOW_BARS as maxBars, nextBucket, rangeDateLabel, rangeSlotCount, shiftBucket } from './chart.js'

export const chartWindowLimit = 8
const validFrame = (frame) => Object.prototype.hasOwnProperty.call(duration, frame)
const validZone = explicitChartZone
function geometry(value) {
  if (
    !value ||
    !Number.isInteger(value.barCapacity) ||
    value.barCapacity < 1 ||
    value.barCapacity > maxBars ||
    !Number.isFinite(value.firstFraction) ||
    value.firstFraction < -0.5 ||
    value.firstFraction > 1.5
  )
    return {}
  return { barCapacity: value.barCapacity, firstFraction: value.firstFraction }
}
function ratio(value) {
  return Number.isInteger(value) && value >= 0 && value <= 100 ? { anchorPercent: value } : {}
}

export function visibleWindow(visible, frame, zone, now = Date.now()) {
  const { from, to, count } = visible || {}
  if (
    !validFrame(frame) ||
    !validZone(zone) ||
    !Number.isInteger(count) ||
    count < 1 ||
    count > maxBars ||
    !Number.isSafeInteger(from) ||
    !Number.isSafeInteger(to) ||
    from > to ||
    to > now
  )
    return null
  const start = Math.max(from, dateInput('2009-01-01', zone))
  const end = Math.min(now, nextBucket(to, frame) - 1)
  return start <= end ? { start, end, frame, zone, ...geometry(visible) } : null
}
export function windowKey(w) {
  return [w.start, bucketStart(w.end, w.frame), w.frame, w.zone].join('/')
}
export function readWindows(raw, now = Date.now()) {
  if (!Array.isArray(raw)) return []
  const result = [],
    seen = new Set()
  for (const w of raw) {
    if (
      !w ||
      !validFrame(w.frame) ||
      !validZone(w.zone) ||
      !Number.isSafeInteger(w.start) ||
      !Number.isSafeInteger(w.end) ||
      w.start < dateInput('2009-01-01', w.zone) ||
      w.end < w.start ||
      w.end > now
    )
      continue
    const key = windowKey(w)
    if (seen.has(key)) continue
    const { start, end, frame, zone } = w
    result.push({ start, end, frame, zone, ...geometry(w), ...ratio(w.anchorPercent) })
    seen.add(key)
    if (result.length === chartWindowLimit) break
  }
  return result
}
export function windowView(w) {
  const step = { unit: 'span', span: w.end - w.start + 1, anchor: w.start }
  return {
    kind: 'range',
    start: w.start,
    end: w.end,
    frame: w.frame,
    timed: true,
    savedWindow: true,
    step,
    ...geometry(w),
    label: rangeDateLabel({ ...w, timed: true }, w.zone)
  }
}
// Query each side independently. An end-only query returns the last traded
// bars up to that open, while a start-only query returns the earliest after it.
export async function fetchPointContext(view, frame, now, read, active) {
  const open = bucketStart(view.time, frame)
  const after = nextBucket(open, frame)
  const capacity = Math.max(1, Math.min(maxBars, view.barCapacity || 64))
  const left = Math.round(capacity * view.pointPercent / 100)
  async function side(earlier, count) {
    const rows = []
    let cursor = earlier ? open : after
    let info = {}
    while (rows.length < count && cursor >= 0 && cursor <= now && active()) {
      const limit = Math.min(HISTORY_PAGE_SIZE, count - rows.length)
      const page = await read(earlier ? { endTime: cursor } : { startTime: cursor }, limit)
      if (!active()) return null
      if (!rows.length || (!earlier && page.rows.length)) info = page
      const bars = page.rows
      if (bars.some(([t]) => t > now || (earlier ? t > cursor : t < cursor)))
        throw Error('定位行情超出请求边界')
      if (earlier) rows.unshift(...bars)
      else rows.push(...bars)
      if (bars.length < limit) break
      cursor = earlier ? bars[0][0] - 1 : nextBucket(bars[bars.length - 1][0], frame)
    }
    return { ...info, rows }
  }
  const [past, future] = await Promise.all([side(true, left + 121), side(false, capacity - left + 2)])
  if (!active() || !past || !future) return null
  // A quiet interval has no trade candle at the requested time.
  if (past.rows[past.rows.length - 1]?.[0] !== open) return { ...past, rows: [] }
  const lastPage = future.rows.length ? future : past
  return { ...past, asOf: lastPage.asOf, asOfPrecision: lastPage.asOfPrecision,
    rows: [...past.rows, ...future.rows] }
}
// A short or empty page can be a gap in the archive. Fixed calendar windows have
// a bounded number of time slots, so request each whole block independently.
export async function fetchFixedWindow(params, frame, read, active) {
  const slots = rangeSlotCount(params.startTime, params.endTime, frame)
  if (!slots || slots > maxBars + 120) throw Error('固定周期日期范围无效')
  const rows = []
  let latest
  for (let start = params.startTime; start <= params.endTime;) {
    if (!active()) return null
    const next = shiftBucket(bucketStart(start, frame), frame, HISTORY_PAGE_SIZE)
    const end = Math.min(params.endTime, next - 1)
    const page = await read({ startTime: start, endTime: end }, rangeSlotCount(start, end, frame))
    if (!active()) return null
    if (page.rows.length > HISTORY_PAGE_SIZE || page.rows.some(([time], i) =>
      !Number.isSafeInteger(time) || time < start || time > end || (i && time <= page.rows[i-1][0])))
      throw Error('返回的 K 线超出所选日期范围')
    if (!latest || page.rows.length) latest = page
    rows.push(...page.rows)
    start = next
  }
  return { ...latest, rows }
}
// Wide viewports can contain more than one history page. Continue from the
// last returned open, including when the venue has gaps between trades.
export async function fetchWindowPages(first, params, frame, read, active) {
  let page = first.rows
  let latest = first
  const rows = [...page]
  while (
    page.length === HISTORY_PAGE_SIZE &&
    nextBucket(page[page.length - 1][0], frame) <= params.endTime
  ) {
    const startTime = nextBucket(page[page.length - 1][0], frame)
    const result = await read({ ...params, startTime })
    if (!active()) return null
    page = result.rows
    if (
      page.some((r) => r[0] < startTime || r[0] > params.endTime) ||
      rows.length + page.length > maxBars + HISTORY_PAGE_SIZE
    )
      throw Error('复盘区间数据超出可显示范围')
    rows.push(...page)
    if (page.length) latest = result
  }
  return { ...first, ...latest, rows }
}
