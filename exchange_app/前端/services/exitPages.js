import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'

// Account history and individual child fills share private, cursor-based pages. A new
// scope invalidates any previous response even when both requests target the same URL.
export function useExitPages(
  scope,
  { token, request, validate, revision, interval = 0, requiresAuth = true, pageSize = 20 }
) {
  const size = computed(() => (typeof pageSize === 'function' ? pageSize() : pageSize))
  const page = shallowRef(null),
    items = shallowRef([]),
    trail = shallowRef([]),
    next = ref(''),
    error = ref(''),
    busy = ref(false)
  let pendingRevision = false,
    version = 0,
    timer
  function reset() {
    version++
    pendingRevision = false
    clearTimeout(timer)
    items.value = []
    page.value = null
    next.value = ''
    error.value = ''
    busy.value = false
  }
  async function read() {
    const path = scope.value
    if (!path || (requiresAuth && !token.value)) return
    const anchor = trail.value[trail.value.length - 1],
      v = ++version
    clearTimeout(timer)
    busy.value = true
    pendingRevision = false
    try {
      const r = await request(
        path +
          (path.includes('?') ? '&' : '?') +
          'limit=' + size.value +
          (anchor ? '&before=' + encodeURIComponent(anchor) : '')
      )
      if (v !== version) return
      if (!Array.isArray(r.items) || !validate(r) || (r.next !== null && typeof r.next !== 'string'))
        throw Error('记录与当前账户请求不一致')
      items.value = r.items
      page.value = r
      next.value = r.next || ''
      error.value = ''
    } catch (e) {
      if (v === version) error.value = e.message
    } finally {
      if (v === version) {
        busy.value = false
        if (pendingRevision) timer = setTimeout(read, 80)
        else {
          const delay = typeof interval === 'function' ? interval(page.value) : interval
          if (delay > 0) timer = setTimeout(read, delay)
        }
      }
    }
  }
  function forward() {
    if (next.value && !busy.value) {
      trail.value = [...trail.value, next.value]
      reset()
      read()
    }
  }
  function back() {
    if (trail.value.length && !busy.value) {
      trail.value = trail.value.slice(0, -1)
      reset()
      read()
    }
  }
  watch(
    [scope, token, size],
    () => {
      reset()
      trail.value = []
      read()
    },
    { immediate: true, flush: 'sync' }
  )
  if (revision)
    watch(revision, () => {
      if (busy.value) pendingRevision = true
      else if (scope.value) read()
    })
  onScopeDispose(reset)
  return { page, items, trail, next, error, busy, forward, back, read }
}
