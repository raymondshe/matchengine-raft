import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import { token, profile, platformApiOrigin, command, conditionReceipt, newKey } from './platform.js'
import { pendingFingerprint } from '../utils/pending.js'

// Persist the approved terms and operation ID before the network request so a
// page reload can query the same private receipt without submitting another order.
export function useConditionCommand(owner, scope, accepted, receipt = conditionReceipt, matches) {
  const pending = shallowRef(null),
    busy = ref(false),
    error = ref(''),
    unseen = ref(false)
  const key = computed(
    () =>
      'exchange.conditions.v1.' +
      pendingFingerprint(JSON.stringify([platformApiOrigin, owner.value, scope.value]))
  )
  let generation = 0
  function current(v) {
    return v === generation && owner.value === profile.value?.user?.id && !!token.value
  }
  function clear() {
    uni.removeStorageSync(key.value)
    pending.value = null
    unseen.value = false
    error.value = ''
  }
  async function run(lookup) {
    const original = pending.value,
      v = generation
    if (!original || busy.value || !current(v)) return
    busy.value = true
    error.value = ''
    try {
      const item = lookup
        ? await receipt(original.body, original.nonce)
        : await command(original.body, original.nonce)
      if (!current(v)) return
      if (!item) {
        unseen.value = true
        error.value = '尚未查到回执，可用原编号重试。'
      } else {
        if (item.owner !== owner.value || !item.id || (matches && !matches(item,original.body)))
          throw Error('条件单回执与本次操作不一致')
        clear()
        accepted(item)
      }
    } catch (e) {
      if (!current(v)) return
      if (!lookup && !e.tradeBusy && e.status >= 400 && e.status < 500) clear()
      error.value = e.message
    } finally {
      if (v === generation) busy.value = false
    }
  }
  function submit(body) {
    if (pending.value || busy.value || !current(generation)) return
    const entry = { body, nonce: newKey() }
    uni.setStorageSync(key.value, entry)
    pending.value = entry
    return run(false)
  }
  watch(
    [key, token],
    () => {
      generation++
      error.value = ''
      busy.value = false
      unseen.value = false
      const saved = token.value && uni.getStorageSync(key.value)
      pending.value = saved?.nonce && saved?.body ? saved : null
      if (pending.value) run(true)
    },
    { immediate: true, flush: 'sync' }
  )
  onScopeDispose(() => {
    generation++
  })
  return {
    pending,
    busy,
    error,
    unseen,
    submit,
    lookup: () => run(true),
    retry: () => unseen.value && run(false)
  }
}
