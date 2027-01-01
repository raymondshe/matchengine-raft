import { computed, shallowRef, watch, onScopeDispose } from 'vue'
import { accountMarkerPage } from '../utils/accountChart.js'
const viewportCandles = 8193

// The visible window comes from the native chart, which can page beyond the Vue history buffer.
// All account data stays in this component's memory for the lifetime of its authenticated scope.
export function useAccountMarkers(context, times, accountRevision, { request, refresh, token }) {
  const markers = shallowRef([]),
    state = shallowRef('idle'),
    error = shallowRef('')
  const scope = computed(() => (context.value ? JSON.stringify(context.value) : ''))
  const dates = computed(() => times.value.join(','))
  const publishedDates = shallowRef(null)
  let generation = 0,
    job = null,
    timer,
    pending = false,
    pages = new Map(),
    lastProfileRead = 0
  function reset() {
    generation++
    job = null
    pending = false
    clearTimeout(timer)
    pages = new Map()
    markers.value = []
    publishedDates.value = null
    lastProfileRead = 0
    state.value = 'idle'
    error.value = ''
  }
  function schedule(delay = 140) {
    clearTimeout(timer)
    if (!context.value) return
    if (job) {
      pending = true
      return
    }
    timer = setTimeout(read, delay)
  }
  async function read() {
    const ctx = context.value
    if (!ctx || job) return
    const current = ++generation,
      key = dates.value,
      chartScope = scope.value,
      session = token.value
    const valid = () =>
      generation === current &&
      session === token.value &&
      chartScope === scope.value &&
      key === dates.value
    job = current
    const chunks = [],
      opens = times.value
    for (let i = 0; i < opens.length; i += viewportCandles)
      chunks.push(opens.slice(i, i + viewportCandles))
    if (!chunks.length) chunks.push([])
    if (!pages.size) state.value = 'loading'
    let pollDelay = 4000
    try {
      const next = new Map()
      let revision = null,
        consistent = true
      for (const group of chunks) {
        const id = group.join(','),
          previous = pages.get(id)
        const query = {
          source: ctx.source,
          symbol: ctx.symbol,
          interval: ctx.interval,
          account: ctx.account,
          times: group
        }
        if (previous) query.known = previous.tag
        const result = await request('/klines/mine', 'POST', query)
        if (!valid()) return
        const page = accountMarkerPage(result, query, previous)
        if (revision !== null && revision !== page.revision) consistent = false
        revision = page.revision
        next.set(id, page)
      }
      const changed = next.size !== pages.size || [...next].some(([id, p]) => pages.get(id) !== p)
      if (changed) markers.value = [...next.values()].flatMap((p) => p.markers)
      pages = next
      publishedDates.value = key
      error.value = ''
      // Extra-wide plots can need several reads. Show verified per-candle executions immediately,
      // and publish a combined count only when every part belongs to the same account revision.
      state.value = consistent ? 'ready' : 'partial'
      if (!consistent) pollDelay = 1500
      if (revision !== accountRevision.value && Date.now() - lastProfileRead >= 1500) {
        lastProfileRead = Date.now()
        refresh(false)
      }
    } catch (e) {
      if (valid()) {
        error.value = e.message || '个人成交读取失败'
        state.value = 'error'
      }
    } finally {
      if (job === current) {
        job = null
        const next = pending ? 140 : pollDelay
        pending = false
        schedule(next)
      }
    }
  }
  watch(
    [scope, token],
    () => {
      reset()
      schedule(0)
    },
    { immediate: true, flush: 'sync' }
  )
  watch([dates, accountRevision], () => schedule())
  onScopeDispose(reset)
  const windowState = computed(() =>
    state.value === 'ready' && publishedDates.value !== dates.value ? 'loading' : state.value
  )
  return { markers, state: windowState, error, retry: () => schedule(0) }
}
