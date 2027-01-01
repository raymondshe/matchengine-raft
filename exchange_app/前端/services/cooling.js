import { computed, onScopeDispose, watch } from 'vue'
import { profile, refresh } from './platform.js'
import { useChartVisibility } from '../components/chart/navigation.js'

// The server owns both endpoints of a period. A local timer only requests
// fresh state, and never enables a restricted action by itself.
export function useCooling(market) {
  const visible = useChartVisibility()
  const lock = computed(() => profile.value?.cooling?.[market] || null)
  let timer
  function reset() {
    clearTimeout(timer)
    if (!lock.value || !visible.value) return
    const remaining = lock.value.untilMs - profile.value.cooling.serverMs
    const recheck = async () => {
      if (!visible.value || !lock.value) return
      try {
        await refresh(false)
      } catch {
        if (visible.value && lock.value) timer = setTimeout(recheck, 10000)
      }
    }
    timer = setTimeout(recheck, Math.min(Math.max(1000, remaining + 50), 1200000))
  }
  watch([visible, () => profile.value?.cooling], reset, { immediate: true })
  onScopeDispose(() => clearTimeout(timer))
  return lock
}
