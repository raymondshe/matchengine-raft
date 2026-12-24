import { ref, shallowRef, watch, onScopeDispose } from 'vue'
import { pendingFingerprint } from '../utils/pending.js'

// Persist just the operation key, scoped to one account and backend. A missing
// receipt can be abandoned atomically before a new review is allowed.
export function useBatchSubmission(owner, { token, origin, store, request, accepted }, operation) {
  const pending = ref(''),
    busy = ref(false),
    error = ref(''),
    missing = ref(false),
    result = shallowRef(null)
  let generation = 0
  const storageKey = () =>
    operation.prefix + pendingFingerprint(JSON.stringify([origin, owner.value]))
  function remember(nonce) {
    if (nonce) store.set(storageKey(), nonce)
    else if (store.get(storageKey()) === pending.value) store.remove(storageKey())
    pending.value = nonce || store.get(storageKey()) || ''
  }
  function posted(batch, key) {
    if (!operation.validResult(batch, owner.value, key)) throw Error(operation.label+'回执与当前账户或批次不符')
    remember('')
    missing.value = false
    error.value = ''
    result.value = batch
    accepted?.(batch)
  }
  async function lookup(abandon = false) {
    if (!pending.value || busy.value || !token.value) return
    const version = generation,
      key = pending.value
    busy.value = true
    error.value = ''
    try {
      const r = await request(operation.receipt, 'POST', operation.lookupBody(key, abandon), key)
      if (version !== generation) return
      if (r.owner !== owner.value || r.operation !== key || (operation.matchId && r.id !== key)) throw Error('回执与原'+operation.label+'申请不符')
      if (r.status === 'posted') posted(r.batch, key)
      else if (r.status === 'abandoned') {
        remember('')
        missing.value = false
        error.value = '原申请已结束，可重新核对'
      } else if (r.status === 'missing') {
        missing.value = true
        error.value = '尚无已提交回执，可重新查询或结束原申请'
      } else throw Error('回执状态无效')
    } catch (e) {
      if (version === generation) error.value = e.message
    } finally {
      if (version === generation) busy.value = false
    }
  }
  async function submit(q) {
    if (busy.value || pending.value || !token.value) return false
    const saved = store.get(storageKey())
    if (saved) {
      pending.value = saved
      await lookup()
      return false
    }
    if (!operation.validQuote(q, owner.value) || !q.authorization) {
      error.value = '请重新获取本账户的'+operation.label+'试算'
      return false
    }
    const version = generation,
      key = operation.newKey(q)
    remember(key)
    missing.value = false
    result.value = null
    busy.value = true
    error.value = ''
    try {
      const r = await request(
        '/command',
        'POST',
        { kind: operation.command, authorization: q.authorization },
        key
      )
      if (version !== generation) return false
      posted(r, key)
      return true
    } catch (e) {
      if (version !== generation) return false
      error.value = e.message
      if (!e.tradeBusy && e.status >= 400 && e.status < 500 && e.status !== 401) {
        busy.value = false
        await lookup(true)
        if (version === generation && !pending.value && !result.value) error.value = e.message
      }
      return false
    } finally {
      if (version === generation) busy.value = false
    }
  }
  watch(
    [owner, token],
    () => {
      generation++
      busy.value = false
      missing.value = false
      error.value = ''
      result.value = null
      pending.value = owner.value && token.value ? store.get(storageKey()) || '' : ''
      if (pending.value) lookup()
    },
    { immediate: true, flush: 'sync' }
  )
  onScopeDispose(() => {
    generation++
  })
  return { pending, busy, error, missing, result, lookup, submit }
}
