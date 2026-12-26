import { ref, shallowRef, watch } from 'vue'
import { useChartVisibility } from '../components/chart/navigation.js'
import { chartSubscription, streamUrl } from './chartStream.js'
import { platformApiOrigin, request } from './platform.js'
import { compareRevision, depthMessage, readDepth } from '../utils/marketDepth.js'
import { elapsed } from '../utils/elapsed.js'

export function useMarketDepth(source, symbol, step = () => 'raw', enabled = () => true) {
  const visible = useChartVisibility(),
    book = shallowRef(null),
    mode = ref('connecting'),
    error = ref(''),
    fresh = ref(false)
  let retry = () => {}
  watch(
    [source, symbol, visible, step, enabled],
    ([source, symbol, shown, step, enabled], _, cleanup) => {
      let active = true,
        stream,
        loading = false,
        nextPoll = 0,
        confirmed = null
      const topic = { source, symbol, ...(step && step !== 'raw' ? { step } : {}) },
        query = Object.entries(topic)
          .map(([k, v]) => k + '=' + encodeURIComponent(v))
          .join('&')
      book.value = null
      error.value = ''
      fresh.value = false
      mode.value = 'connecting'
      if (!shown || !enabled) {
        retry = () => {}
        return
      }
      function accept(msg) {
        if (msg.event === 'snapshot') {
          const snapshot = readDepth(msg, topic)
          // A slower HTTP result can describe an earlier committed book.
          if (book.value && compareRevision(snapshot.revision, book.value.revision) < 0) return false
          book.value = snapshot
        } else if (msg.revision !== book.value?.revision) return false
        confirmed = elapsed()
        fresh.value = true
        error.value = ''
        return true
      }
      async function poll() {
        if (loading || !active) return
        loading = true
        try {
          const data = await request('/depth?' + query)
          if (active && (!stream?.healthy || !fresh.value) && accept(data)) mode.value = 'poll'
        } catch (e) {
          if (active && (!stream?.healthy || !fresh.value)) {
            error.value = e.message
            fresh.value = false
            if ([429, 451, 418].includes(e.status)) nextPoll = elapsed() + 60000
          }
        } finally {
          loading = false
        }
      }
      const url = streamUrl(
        platformApiOrigin,
        typeof location === 'undefined' ? null : location,
        topic,
        '/depth/stream'
      )
      if (url && typeof uni.connectSocket === 'function') {
        stream = chartSubscription({
          url,
          topic,
          connect: (args) => uni.connectSocket(args),
          validate: depthMessage,
          now: elapsed,
          receive(msg) {
            if (active && !accept(msg)) throw Error('盘口序号倒退')
          },
          state(state, reason, code) {
            if (!active) return
            if (state === 'fallback') {
              fresh.value = false
              nextPoll = [429, 451, 418].includes(code) ? elapsed() + 60000 : 0
              if (reason) error.value = reason
            }
            mode.value = state
          }
        })
      }
      nextPoll = elapsed() + (stream ? 1100 : 0)
      function tick() {
        stream?.tick()
        if (confirmed !== null && elapsed() - confirmed > 16000) fresh.value = false
        if ((!stream?.healthy || !fresh.value) && elapsed() >= nextPoll) {
          nextPoll = elapsed() + (source.startsWith('venue-') ? 2500 : 6000)
          poll()
        }
      }
      retry = () => {
        nextPoll = 0
        tick()
      }
      const timer = setInterval(tick, 450)
      tick()
      cleanup(() => {
        active = false
        clearInterval(timer)
        stream?.stop()
      })
    },
    { immediate: true, flush: 'sync' }
  )
  return { book, mode, error, fresh, retry: () => retry() }
}
