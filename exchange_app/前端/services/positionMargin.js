import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { pendingFingerprint } from '../utils/pending.js'

export function usePositionMargin(p, { token, request, command, origin, store, changed }) {
  const snapshot = shallowRef(null),
    proposed = shallowRef(null),
    receipt = shallowRef(null)
  const direction = ref('add'),
    amount = ref(''),
    busy = ref(false),
    error = ref(''),
    pending = ref(''),
    missing = ref(false),
    historyVersion = ref(0)
  const limit = computed(() =>
    direction.value === 'add' ? snapshot.value?.maxAdd : snapshot.value?.maxRemove
  )
  const storage = computed(
    () => 'exchange.position.margin.' + pendingFingerprint(JSON.stringify([origin, p.owner, p.contract]))
  )
  const endpoint = computed(() => '/positions/margin?contract=' + encodeURIComponent(p.contract))
  let generation = 0
  async function perform(task) {
    if (busy.value || !token.value) return
    const v = ++generation
    busy.value = true
    error.value = ''
    try {
      await task(() => v === generation)
    } catch (err) {
      if (v === generation) error.value = err.message
    } finally {
      if (v === generation) busy.value = false
    }
  }
  function checked(data) {
    if (data.owner !== p.owner || data.contract !== p.contract) throw Error('仓位回报与当前账户不一致')
    return data
  }
  function forget(tag) {
    if (store.getStorageSync(storage.value) === tag) store.removeStorageSync(storage.value)
    pending.value = ''
    missing.value = false
  }
  function completed(item) {
    const expected = proposed.value
    if (
      item?.contract !== p.contract || !item.id || (item.owner && item.owner !== p.owner) ||
      !['add', 'remove'].includes(item.direction) || typeof item.amount !== 'string' ||
      (expected && (item.direction !== expected.direction || item.amount !== expected.amount))
    ) throw Error('调整回报与当前仓位不一致')
    forget(pending.value)
    receipt.value = item
    proposed.value = null
    amount.value = ''
    historyVersion.value++
    changed()
  }
  async function readSnapshot(valid) {
    try {
      const data = await request(endpoint.value)
      if (valid()) snapshot.value = checked(data)
    } catch (e) {
      if (valid() && (e.status === 401 || e.status === 422)) snapshot.value = null
      throw e
    }
  }
  function reload() {
    return perform(async (valid) => {
      if (pending.value) {
        const result = await request('/positions/margin/receipt', 'POST', {
          contract: p.contract,
          quote: pending.value
        })
        if (!valid()) return
        checked(result)
        if (result.item) completed(result.item)
        else missing.value = true
      } else proposed.value = null
      await readSnapshot(valid)
    })
  }
  function edited() {
    proposed.value = null
    receipt.value = null
    error.value = ''
  }
  function choose(d) {
    if (d !== direction.value) {
      edited()
      direction.value = d
      amount.value = ''
    }
  }
  function maximum() {
    edited()
    amount.value = limit.value === '0' ? '' : limit.value
  }
  function resetPending() {
    forget(pending.value)
    proposed.value = null
    receipt.value = null
    amount.value = ''
    reload()
  }
  function preview() {
    return perform(async (valid) => {
      const side = direction.value,
        value = String(amount.value).trim()
      const data = await request(
        endpoint.value + '&direction=' + side + '&amount=' + encodeURIComponent(value)
      )
      if (!valid() || side !== direction.value || value !== String(amount.value).trim()) return
      snapshot.value = checked(data)
      proposed.value = data.proposal
    })
  }
  function submit() {
    const proposal = proposed.value
    if (!proposal) return
    return perform(async (valid) => {
      const body = {
        kind: 'position_margin',
        contract: p.contract,
        direction: proposal.direction,
        amount: proposal.amount,
        quote: proposal.quote
      }
      pending.value = proposal.quote
      missing.value = false
      // Persist only the opaque confirmation ID. A later launch can read the result without resubmitting.
      store.setStorageSync(storage.value, proposal.quote)
      try {
        const data = await command(body, proposal.quote)
        if (!valid()) return
        completed(data)
      } catch (e) {
        if (!valid()) return
        if (!e.tradeBusy && e.status >= 400 && e.status < 500) {
          forget(proposal.quote)
          proposed.value = null
          try {
            await readSnapshot(valid)
          } catch {}
        }
        throw e
      }
      await readSnapshot(valid)
    })
  }
  watch(
    [token, () => p.owner, () => p.contract],
    () => {
      generation++
      busy.value = false
      snapshot.value = null
      proposed.value = null
      receipt.value = null
      error.value = ''
      amount.value = ''
      direction.value = 'add'
      missing.value = false
      pending.value = token.value && p.owner && p.contract ? store.getStorageSync(storage.value) || '' : ''
      if (token.value && p.owner && p.contract) reload()
    },
    { immediate: true, flush: 'sync' }
  )
  onScopeDispose(() => {
    generation++
  })

  return {
    snapshot,
    proposed,
    receipt,
    direction,
    amount,
    busy,
    error,
    pending,
    missing,
    historyVersion,
    limit,
    edited,
    choose,
    maximum,
    resetPending,
    preview,
    submit,
    reload
  }
}
