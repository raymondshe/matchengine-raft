import { onScopeDispose, ref, watch } from 'vue'
import { exchangeClock } from '../utils/candleClock.js'
import { elapsed } from '../utils/elapsed.js'
import { request } from './platform.js'

const clock = exchangeClock(() => request('/time'), elapsed)

export function useCandleClock(visible) {
  const serverTime = ref(null)
  let generation = 0, timer
  function stop() {
    generation++
    clearTimeout(timer)
    serverTime.value = null
  }
  function tick(current) {
    if (current !== generation) return
    // Keep counting even while a background resynchronization is waiting for the network.
    clock.sync()
    serverTime.value = clock.now()
    const delay = serverTime.value == null ? 1000 : 1001 - serverTime.value % 1000
    timer = setTimeout(() => tick(current), delay)
  }
  watch(visible, shown => {
    stop()
    if (shown) {
      const current = generation
      clock.sync(true).then(() => tick(current))
    }
  }, { immediate: true, flush: 'sync' })
  onScopeDispose(stop)
  return serverTime
}
