import { ref, shallowRef, watch, onMounted, onBeforeUnmount } from 'vue'
import { chartSubscription, streamUrl } from './chartStream.js'
import { fetchFixedWindow, fetchPointContext, fetchWindowPages } from '../utils/chartWindows.js'
import { useChartVisibility } from '../components/chart/navigation.js'
import archive from '../data/market-detail.json'
import markArchive from '../data/futures-history.json'
import { request, platformApiOrigin } from './platform.js'
import {
  HISTORY_PAGE_SIZE as PAGE,
  archivedBars,
  bucketStart,
  chartSnapshot,
  normalizeBars,
  initialQuery,
  fitsView,
  nextBucket,
  duration
} from '../utils/chart.js'

const CACHE = 'exchange.chart.history.v1'
const localSource = (s) => s.startsWith('venue-')
const cacheId = (source, symbol, frame) =>
  (localSource(source) ? platformApiOrigin + '/' : '') + [source, symbol, frame].join('/')
function readCache() {
  try {
    const value = uni.getStorageSync(CACHE)
    return Array.isArray(value)
      ? value.filter((item) => typeof item?.id === 'string' && Array.isArray(item.rows))
      : []
  } catch {
    return []
  }
}
function cacheLatest(id, rows, info) {
  try {
    const items = readCache().filter((item) => item.id !== id)
    items.unshift({ id, rows: rows.slice(-PAGE), asOf: info.asOf, asOfPrecision: info.asOfPrecision, reference: info.reference })
    uni.setStorageSync(CACHE, items.slice(0, 6))
  } catch {}
}
async function fetchPage(source, symbol, frame, params, limit = PAGE) {
  const values = { source, symbol, interval: frame, limit, details: true, ...params }
  if (['spot', 'venue-spot', 'venue-perp'].includes(source)) values.activity = true
  const query = Object.entries(values)
    .map(([k, v]) => k + '=' + encodeURIComponent(v))
    .join('&')
  const data = await request('/klines?' + query)
  if (Array.isArray(data)) return { rows: normalizeBars(data), asOf: null, status: '' }
  if (data?.source !== source || !Array.isArray(data.rows)) throw new Error('行情来源或数据格式不符')
  return {
    rows: normalizeBars(data.rows, data.activity),
    asOf: Number.isSafeInteger(data.asOf) ? data.asOf : null,
    asOfPrecision: data.asOfPrecision,
    reference: data.reference,
    status: data.status
  }
}
// Verify off-screen drawing anchors against the same exchange buckets read by the chart.
export async function drawingCandleTime(source, symbol, frame, timestamp) {
  const start = bucketStart(timestamp, frame)
  const rows = source === 'mark-archive'
    ? archivedBars(markArchive[symbol], frame)
    : (await fetchPage(source, symbol, frame, {startTime:start, endTime:nextBucket(start, frame)-1}, 1)).rows
  return rows.some(row => row[0] === start) ? start : null
}

export function useChartHistory(symbol, frame, source, view) {
  const seed = shallowRef(null),
    addition = shallowRef(null),
    recent = shallowRef([]),
    tail = shallowRef(null),
    state = ref('loading'),
    info = shallowRef({ asOf: null, status: '' }),
    transport = ref(''),
    active = useChartVisibility(),
    error = ref(''),
    restricted = ref(false),
    busy = ref(false)
  let version = 0,
    serial = 0,
    last = 0,
    receivedAt = 0,
    nextPoll = 0,
    timer,
    ticking = 0,
    delivery = 0,
    candleRevision = 0,
    stream,
    pageRetry = null,
    unsaved = null,
    savedAt = 0
  function publish(rows, remote, selection) {
    last = rows.length ? rows[rows.length - 1][0] : 0
    candleRevision = ++serial
    seed.value = {
      version,
      revision: candleRevision,
      rows,
      remote,
      view: selection,
      source: source.value,
      symbol: symbol.value,
      frame: frame.value
    }
  }
  function schedulePoll() {
    const interval = restricted.value
      ? 60000
      : source.value === 'mark-archive' && !error.value
        ? 600000
        : frame.value === '1s' && !error.value
          ? 1000
          : 10000
    nextPoll = Date.now() + interval
  }
  function flushSnapshot() {
    if (!unsaved) return
    cacheLatest(unsaved.id, unsaved.rows, unsaved.info)
    unsaved = null
    savedAt = Date.now()
  }
  function remember(rows, first = false) {
    if (view.value.kind !== 'latest') return
    if (first) recent.value = rows
    else {
      const merged = new Map(recent.value.map((row) => [row[0], row]))
      for (const row of rows) merged.set(row[0], row)
      recent.value = [...merged.values()].sort((a, b) => a[0] - b[0]).slice(-PAGE)
    }
    unsaved = {
      id: cacheId(source.value, symbol.value, frame.value),
      rows: recent.value,
      info: info.value
    }
    if (first || Date.now() - savedAt >= 15000) flushSnapshot()
  }
  function patch(rows) {
    if (!rows.length) return
    tail.value = { version, baseRevision: candleRevision, revision: ++serial, rows }
    candleRevision = serial
    last = rows[rows.length - 1][0]
  }
  function resync() {
    if (view.value.kind === 'latest' && state.value === 'ready') publish(recent.value, true, view.value)
  }
  function liveMessage(msg) {
    const full = msg.event === 'snapshot'
    const rows = msg.event === 'heartbeat' ? [] : normalizeBars(msg.rows, msg.activity)
    if (msg.event !== 'heartbeat' && rows.length !== msg.rows.length)
      throw new Error('行情推送数据格式不符')
    const asOf = Number.isSafeInteger(msg.asOf) ? msg.asOf : null
    info.value = { status: msg.status, asOf, asOfPrecision: msg.asOfPrecision, reference: msg.reference ?? info.value.reference }
    receivedAt = Date.now()
    if (msg.event === 'heartbeat') return
    delivery++
    restricted.value = false
    if (!pageRetry) error.value = ''
    let replace = !last || !recent.value.length || !seed.value.remote
    if (full && !replace) {
      // Preserve panned history and zoom on a reconnect when the shared window still overlaps.
      const byTime = new Map(rows.map((r) => [r[0], r]))
      replace =
        !byTime.has(last) ||
        recent.value.some(
          (r) =>
            r[0] < last && r[0] >= rows[0][0] && JSON.stringify(r) !== JSON.stringify(byTime.get(r[0]))
        )
    }
    if (!full && rows.some((r) => r[0] < last)) replace = true
    remember(rows, full)
    if (replace) publish(recent.value, true, view.value)
    else patch(rows.filter((r) => r[0] >= last))
    state.value = recent.value.length ? 'ready' : 'empty'
  }
  function startStream(seq) {
    const topic = { source: source.value, symbol: symbol.value, interval: frame.value }
    if (view.value.kind !== 'latest' || !(localSource(topic.source) || topic.source === 'spot'))
      return false
    const url = streamUrl(platformApiOrigin, typeof location === 'undefined' ? null : location, topic)
    if (!url || typeof uni.connectSocket !== 'function') {
      transport.value = 'fallback'
      return false
    }
    nextPoll = Date.now() + 1600
    stream = chartSubscription({
      url,
      topic,
      connect: (args) => uni.connectSocket(args),
      receive: (msg) => {
        if (seq === version && active.value) liveMessage(msg)
      },
      state: (mode) => {
        if (seq !== version || !active.value) return
        transport.value = mode
        if (mode === 'fallback') nextPoll = Math.min(nextPoll, Date.now())
      }
    })
    return true
  }
  function load() {
    stream?.stop()
    stream = null
    transport.value = ''
    busy.value = false
    ticking = 0
    const seq = ++version,
      selection = view.value,
      s = source.value,
      f = frame.value,
      pair = symbol.value
    const id = cacheId(s, pair, f),
      params = initialQuery(selection, f, Date.now())
    pageRetry = null
    restricted.value = false
    flushSnapshot()
    recent.value = []
    savedAt = 0
    info.value = { asOf: null, status: '' }
    error.value = ''
    const entry = readCache().find((item) => item.id === id)
    const packaged = localSource(s)
      ? []
      : archivedBars(s === 'mark' || s === 'mark-archive' ? markArchive[pair] : archive[pair]?.bars, f)
    const snapshot = chartSnapshot(entry, packaged, selection, f, params)
    const cached = snapshot.rows
    info.value = { asOf: snapshot.asOf, status: snapshot.status, asOfPrecision: snapshot.asOfPrecision, reference: entry?.reference }
    state.value = cached.length ? 'cached' : 'loading'
    publish(cached, false, selection)
    if (active.value && !startStream(seq)) return refreshInitial(seq)
  }
  async function refreshInitial(seq) {
    const before = delivery
    const current = () => seq === version && active.value && before === delivery && !stream?.healthy
    const selection = view.value,
      s = source.value,
      f = frame.value,
      pair = symbol.value
    const params = initialQuery(selection, f, Date.now())
    busy.value = true
    try {
      const read = (p, limit) => fetchPage(s, pair, f, p, limit)
      let result
      if (selection.fixedFrame) result = await fetchFixedWindow(params, f, read, current)
      else if (selection.kind === 'point' && Number.isInteger(selection.pointPercent))
        result = await fetchPointContext(selection, f, Date.now(), read, current)
      else result = await read(params)
      if (!current()) return
      if (selection.savedWindow && !selection.fixedFrame) result = await fetchWindowPages(result,params,f,read,current)
      if (!result || !current()) return
      const rows = fitsView(result.rows, selection, f) ? result.rows : []
      info.value = {
        status: result.status,
        asOf: rows.length ? result.asOf : null,
        asOfPrecision: result.asOfPrecision,
        reference: result.reference
      }
      restricted.value = false
      remember(rows, true)
      publish(rows, true, selection)
      receivedAt = Date.now()
      state.value = rows.length ? 'ready' : 'empty'
      error.value = ''
    } catch (e) {
      if (!current()) return
      const cached = seed.value?.rows.length > 0
      state.value = cached ? 'cached' : 'error'
      restricted.value = e.status === 451
      error.value = restricted.value
        ? e.message + (cached ? '，显示历史快照' : '')
        : cached
          ? '行情未连接，显示历史快照'
          : e.message || '历史行情加载失败'
    } finally {
      if (seq === version) {
        busy.value = false
        schedulePoll()
      }
    }
  }
  async function adjacent(time, direction) {
    const seq = version
    const bounds = direction < 0 ? { endTime: time - 1 } : { startTime: time + 1 }
    const result = await fetchPage(source.value, symbol.value, frame.value, bounds, 1)
    if (version !== seq) return null
    return result.rows.find((r) => (direction < 0 ? r[0] < time : r[0] > time))?.[0] ?? null
  }
  async function page(req) {
    const seq = version
    if (req.version !== seq) return
    const earlier = req.direction === 'forward'
    if (!earlier && (view.value.kind === 'latest' || nextBucket(req.time, frame.value) > Date.now())) {
      addition.value = { ...req, rows: [], more: false, revision: ++serial }
      return
    }
    busy.value = true
    try {
      const { rows: data } = await fetchPage(
        source.value,
        symbol.value,
        frame.value,
        earlier ? { endTime: req.time - 1 } : { startTime: req.time + 1 }
      )
      if (seq !== version) return
      const rows = data.filter((r) => (earlier ? r[0] < req.time : r[0] > req.time))
      addition.value = { ...req, rows, more: rows.length === PAGE, revision: ++serial }
      pageRetry = null
      restricted.value = false
      error.value = ''
    } catch (e) {
      if (seq !== version) return
      // Keep the chart's pending pagination callback for an explicit retry.
      pageRetry = req
      restricted.value = e.status === 451
      error.value = e.message || '历史分页失败'
    } finally {
      if (seq === version) busy.value = false
    }
  }
  async function poll() {
    if (!active.value || stream?.healthy || ticking || busy.value) return
    if (['loading', 'cached', 'error'].includes(state.value)) {
      await refreshInitial(version)
      return
    }
    if (view.value.kind !== 'latest') return
    if (source.value === 'mark-archive') {
      await refreshInitial(version)
      return
    }
    const seq = version
    const before = delivery
    ticking = seq
    try {
      // After a long suspension the latest page can be days ahead of a one-second chart.
      const refreshWindow = !last || Date.now() - receivedAt >= (PAGE - 1) * duration[frame.value]
      const result = await fetchPage(
        source.value,
        symbol.value,
        frame.value,
        refreshWindow ? {} : { startTime: last }
      )
      if (seq !== version || before !== delivery || stream?.healthy || !active.value) return
      const rows = result.rows
      restricted.value = false
      receivedAt = Date.now()
      if (!rows.length) {
        if (!pageRetry) error.value = ''
        return
      }
      info.value = { status: result.status, asOf: result.asOf, asOfPrecision: result.asOfPrecision, reference: result.reference }
      remember(rows, refreshWindow)
      if (!last || (refreshWindow && rows[0][0] > last)) {
        publish(rows, true, view.value)
      } else {
        const newer = rows.filter((r) => r[0] >= last)
        if (newer.length) {
          patch(newer)
        }
      }
      state.value = 'ready'
      if (!pageRetry) error.value = ''
    } catch (e) {
      if (seq === version && active.value && before === delivery && !stream?.healthy && !pageRetry) {
        restricted.value = e.status === 451
        error.value = restricted.value ? e.message + '，保留已加载数据' : '行情更新暂停，保留已加载数据'
      }
    } finally {
      if (ticking === seq) ticking = 0
      if (seq === version) schedulePoll()
    }
  }
  function retry() {
    if (busy.value) return
    if (pageRetry) return page(pageRetry)
    if (state.value === 'ready' && view.value.kind === 'latest') return poll()
    return refreshInitial(version)
  }
  watch([symbol, frame, source, view], load, { immediate: true })
  watch(active, (visible) => {
    if (!visible) {
      stream?.stop()
      stream = null
      transport.value = ''
      delivery++
      flushSnapshot()
    } else if (!startStream(version)) {
      nextPoll = 0
    }
  })
  onMounted(() => {
    timer = setInterval(() => {
      if (!active.value) return
      stream?.tick()
      if (!stream?.healthy && Date.now() >= nextPoll) poll()
    }, 1000)
  })
  onBeforeUnmount(() => {
    version++
    stream?.stop()
    clearInterval(timer)
    flushSnapshot()
  })
  return {
    seed,
    addition,
    tail,
    recent,
    state,
    info,
    transport,
    error,
    restricted,
    busy,
    page,
    retry,
    resync,
    adjacent
  }
}
