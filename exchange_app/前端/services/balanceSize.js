import { onScopeDispose, ref, shallowRef, watch } from 'vue'
import { readBalanceSize } from '../utils/balanceSize.js'

export function useBalanceSize({ terms, amount, owner, session, active, request }) {
  const quote = shallowRef(null),
    percent = ref(0),
    pending = ref(false),
    error = ref('')
  let revision = 0
  function reset() {
    revision++
    quote.value = null
    percent.value = 0
    pending.value = false
    error.value = ''
  }
  watch(amount, reset, { flush: 'sync' })
  watch(
    [() => JSON.stringify(terms.value), owner, session, active],
    () => {
      const chose = percent.value > 0
      reset()
      if (chose) amount.value = ''
    },
    { flush: 'sync' }
  )
  onScopeDispose(reset)
  async function choose(value) {
    if (!active.value || !Number.isInteger(value) || value < 0 || value > 100) return
    reset()
    amount.value = ''
    if (!value) return
    const key = revision,
      who = owner.value
    percent.value = value
    if (!terms.value) {
      error.value = '请先填写委托价格或选择有效盘口档位'
      return
    }
    const t = { ...terms.value, percent: value }
    pending.value = true
    try {
      const result = await request('/orders/balance-size', 'POST', t)
      if (key !== revision) return
      const q = readBalanceSize(result, t, who)
      if (q.usable) amount.value = q.input
      quote.value = q
      percent.value = value
      pending.value = false
    } catch (e) {
      if (key === revision) {
        error.value = e.message
        pending.value = false
      }
    }
  }
  return { quote, percent, pending, error, choose, reset }
}
