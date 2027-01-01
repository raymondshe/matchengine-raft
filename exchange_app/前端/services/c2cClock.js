import { ref, watch, onScopeDispose } from 'vue'
import { request } from './platform.js'
import { observePayment } from '../utils/c2cActivity.js'
import { elapsed } from '../utils/elapsed.js'
export { elapsed }
export async function timedC2cRequest(path) {
  const start = elapsed(),
    r = await request(path)
  return { ...r, clockSample: observePayment(r, start, elapsed()) }
}
export function useC2cTime(visible) {
  const time = ref(elapsed())
  let timer
  watch(
    visible,
    (shown) => {
      clearInterval(timer)
      time.value = shown ? elapsed() : Infinity
      if (shown)
        timer = setInterval(() => {
          time.value = elapsed()
        }, 250)
    },
    { immediate: true, flush: 'sync' }
  )
  onScopeDispose(() => clearInterval(timer))
  return time
}
