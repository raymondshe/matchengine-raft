import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import { useChartVisibility } from '../components/chart/navigation.js'
import { platformApiOrigin, profile, token, request } from './platform.js'
import { validPortfolio } from '../utils/portfolio.js'

const key = 'exchange.hideOverview.' + platformApiOrigin
function readVisibility() {
  try {
    return uni.getStorageSync(key) === 'hide'
  } catch {
    return true
  }
}
export const balancesHidden = ref(readVisibility())
export function toggleBalances() {
  balancesHidden.value = !balancesHidden.value
  try {
    uni.setStorageSync(key, balancesHidden.value ? 'hide' : 'show')
  } catch {
    /* retain the in-memory preference */
  }
}

// A request belongs to one visible page and installation session. Never retain
// amounts or quote samples in storage or reuse them after a session switch.
export function usePortfolio(details = false, enabled = true) {
  const wallet = shallowRef(null),
    error = ref(''),
    busy = ref(false),
    visible = useChartVisibility()
  const owner = computed(() =>
    enabled && visible.value && token.value && profile.value?.user?.role === 'customer'
      ? profile.value.user.id
      : ''
  )
  let version = 0,
    timer,
    expiry,
    disposed = false
  const revision = () => profile.value?.accountStream?.cursor?.movements
  const invalidate = () => {
    version++
    clearTimeout(timer)
    clearTimeout(expiry)
    busy.value = false
    wallet.value = null
    error.value = ''
  }
  const read = async () => {
    clearTimeout(timer)
    const user = owner.value,
      session = token.value
    if (!user || disposed) return
    const start = Date.now(),
      v = ++version,
      previous = revision()
    const current = () => !disposed && v === version && user === owner.value && session === token.value
    busy.value = true
    let next = 12000
    try {
      const r = await request('/wallets/portfolio?details=' + details)
      if (!current()) return
      if (!validPortfolio(r, user, details)) throw Error('资产明细与账户或估值依据不一致')
      const age = Math.max(0, Date.now() - start)
      const ttl = Math.min(24000, r.validUntilMs === null ? 24000 : r.validUntilMs - r.serverMs - age)
      if (ttl <= 0) throw Error('估值依据已过期，请刷新')
      wallet.value = r
      error.value = ''
      clearTimeout(expiry)
      expiry = setTimeout(() => {
        if (wallet.value === r) {
          wallet.value = null
          error.value = '估值已过期，等待刷新'
        }
      }, ttl)
      next = Math.max(1500, Math.min(next, ttl - 300))
    } catch (e) {
      if (current()) {
        wallet.value = null
        error.value = e.message || '读取资产失败'
        next = 6500
      }
    } finally {
      if (current()) {
        busy.value = false
        timer = setTimeout(read, previous === revision() ? next : 350)
      }
    }
  }
  watch(
    [owner, token],
    () => {
      invalidate()
      if (owner.value) read()
    },
    { immediate: true, flush: 'sync' }
  )
  watch(revision, () => {
    if (owner.value && !busy.value) {
      clearTimeout(timer)
      timer = setTimeout(read, 250)
    }
  })
  onScopeDispose(() => {
    disposed = true
    invalidate()
  })
  return { wallet, busy, error, read, owner, visible }
}
