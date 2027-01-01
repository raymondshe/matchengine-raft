import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import { validLadder } from '../utils/exitLadder.js'
import { validExitPlan } from '../utils/positionExits.js'

const amount = (v) => typeof v === 'string' && /^\d{1,32}(?:\.\d{1,8})?$/.test(v)
const signedAmount = (v) => typeof v === 'string' && amount(v.startsWith('-') ? v.slice(1) : v)
const validLot = (lot, hasMark) =>
  lot &&
  typeof lot.id === 'string' &&
  lot.id.length > 0 &&
  (lot.side === 'long' || lot.side === 'short') &&
  [lot.entry, lot.quantity, lot.margin, lot.pendingClose, lot.closeable].every(amount) &&
  [lot.ownTrigger, lot.pairedTrigger].every((v) => v === null || amount(v)) &&
  (hasMark
    ? lot.valuation &&
      signedAmount(lot.valuation.pnl) &&
      signedAmount(lot.valuation.riskEquity) &&
      amount(lot.valuation.maintenance) &&
      typeof lot.valuation.ownTriggered === 'boolean' &&
      typeof lot.valuation.pairedTriggered === 'boolean'
    : lot.valuation === null)

export function usePositionRisk(scope, revision, { token, request, refresh }) {
  const snapshot = shallowRef(null),
    error = ref(''),
    busy = ref(false),
    fresh = ref(false)
  const selectedId = ref(''),
    trail = shallowRef([])
  const before = computed(() => trail.value[trail.value.length - 1] || '')
  const identity = computed(() => (scope.value ? JSON.stringify(scope.value) : ''))
  let epoch = 0,
    timer,
    expiry,
    running = false,
    queued = false,
    previousKey = '',
    lastProfileRead = 0
  function reset() {
    epoch++
    clearTimeout(timer)
    clearTimeout(expiry)
    running = false
    queued = false
    previousKey = ''
    snapshot.value = null
    error.value = ''
    busy.value = false
    fresh.value = false
  }
  function schedule(delay = 0) {
    clearTimeout(timer)
    if (!scope.value) return
    if (running) {
      queued = true
      return
    }
    timer = setTimeout(read, delay)
  }
  async function read() {
    const ctx = scope.value
    if (!ctx || running) return
    running = true
    busy.value = true
    const gen = epoch,
      session = token.value,
      chosen = selectedId.value,
      anchor = before.value
    const key = JSON.stringify([identity.value, chosen, anchor])
    const valid = () =>
      gen === epoch && session === token.value && chosen === selectedId.value && anchor === before.value
    const params = { symbol: ctx.symbol, limit: 20 }
    if (chosen) params.selected = chosen
    if (anchor) params.before = anchor
    if (key === previousKey && snapshot.value) params.known = snapshot.value.tag
    const query = Object.entries(params)
      .map(([k, v]) => k + '=' + encodeURIComponent(v))
      .join('&')
    try {
      const started = Date.now()
      const result = await request('/positions/risk?' + query)
      if (!valid()) return
      if (
        result?.symbol !== ctx.symbol ||
        !Number.isSafeInteger(result.serverTime) ||
        typeof result.frozen !== 'boolean' ||
        typeof result.revision !== 'string' ||
        typeof result.tag !== 'string' ||
        !result.tag ||
        (result.lastTrade != null &&
          !(amount(result.lastTrade.price) && Number.isSafeInteger(result.lastTrade.atMs))) ||
        (result.exitLadder!=null && !validLadder(result,ctx.owner)) ||
        [[result.exitPlan, 'fixed'], [result.trailingPlan, 'trailing']].some(([p,strategy]) => p != null &&
          (!validExitPlan(p) || (p.strategy || 'fixed') !== strategy || (p.owner != null && p.owner !== ctx.owner) ||
            p.contract !== result.exitContract || p.symbol + 'USDT' !== ctx.symbol)) ||
        (result.exitContract != null && result.exitContract !== (chosen || result.selected?.id)) ||
        (result.mark !== null &&
          !(
            amount(result.mark?.price) &&
            Number.isSafeInteger(result.mark.atMs) &&
            typeof result.mark.fresh === 'boolean'
          )) ||
        (result.unchanged
          ? result.tag !== params.known || result.revision !== snapshot.value?.revision
          : !Array.isArray(result.positions) ||
            !Number.isSafeInteger(result.count) ||
            result.count < result.positions.length ||
            !result.positions.every((lot) => validLot(lot, result.mark?.fresh)) ||
            (result.selected !== null && !validLot(result.selected, result.mark?.fresh)) ||
            (result.selected && chosen && result.selected.id !== chosen))
      )
        throw Error('持仓快照与当前交易对不一致')
      const page = result.unchanged
        ? { ...snapshot.value, mark: result.mark, lastTrade: result.lastTrade, serverTime: result.serverTime }
        : result
      snapshot.value = page
      previousKey = key
      // Pin the first actual lot. A later fill opening a new lot must not silently retarget a close action.
      if (!chosen && page.selected) selectedId.value = page.selected.id
      clearTimeout(expiry)
      const remaining = Math.min(
        90000,
        (result.mark?.atMs || 0) + 90000 - result.serverTime - Math.max(0, Date.now() - started)
      )
      fresh.value = !!(result.mark?.fresh && remaining >= 0)
      if (fresh.value)
        expiry = setTimeout(() => {
          fresh.value = false
        }, remaining + 1)
      error.value = ''
      if (result.revision !== revision.value && Date.now() - lastProfileRead >= 1500) {
        lastProfileRead = Date.now()
        refresh(false)
      }
    } catch (e) {
      if (valid()) {
        error.value = e.message || '持仓读取失败'
        fresh.value = false
      }
    } finally {
      if (gen === epoch) {
        running = false
        busy.value = false
        const delay = queued ? 50 : 3500
        queued = false
        schedule(delay)
      }
    }
  }
  watch(
    [identity, token],
    () => {
      reset()
      selectedId.value = ''
      trail.value = []
      lastProfileRead = 0
      schedule()
    },
    { immediate: true, flush: 'sync' }
  )
  watch(revision, () => schedule(100))
  function select(lot) {
    if (!snapshot.value?.positions.some((r) => r.id === lot.id)) return
    selectedId.value = lot.id
    if (snapshot.value.selected?.id !== lot.id)
      snapshot.value = { ...snapshot.value, selected: lot, exitContract: null, exitPlan: null, trailingPlan: null, exitLadder:null }
    previousKey = ''
    schedule()
  }
  function selectContract(id) {
    if (!scope.value || !id) return
    selectedId.value = id
    previousKey = ''
    if (snapshot.value?.selected?.id !== id) snapshot.value = null
    schedule()
  }
  function next() {
    if (!busy.value && snapshot.value?.next) {
      busy.value = true
      trail.value = [...trail.value, snapshot.value.next]
      snapshot.value = { ...snapshot.value, positions: [], next: null }
      schedule()
    }
  }
  function previous() {
    if (!busy.value && trail.value.length) {
      busy.value = true
      trail.value = trail.value.slice(0, -1)
      snapshot.value = { ...snapshot.value, positions: [], next: null }
      schedule()
    }
  }
  onScopeDispose(reset)
  return {
    snapshot,
    error,
    busy,
    fresh,
    selectedId, selectContract,
    page: computed(() => trail.value.length + 1),
    next,
    previous,
    select,
    retry: () => schedule()
  }
}
