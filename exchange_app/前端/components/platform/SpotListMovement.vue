<template>
  <view>
    <button v-if="!item" class="text-btn list-flow-proof" :disabled="busy" @click="open">查看组合减量回执</button>
    <text v-if="error" class="small down block" role="alert">{{error}}</text>
    <view v-if="item" class="list-flow">
      <text class="strong block">主单减量 {{item.before.remaining}} → {{item.remaining}} {{item.symbol}}</text>
      <text class="small block">解除冻结 {{item.released}} · 退回可用 {{item.available}} {{item.asset}}</text>
      <text v-if="item.repayment" class="small block" selectable>逐仓还款 {{item.repaid}} {{item.asset}} · {{item.repayment}}</text>
      <button class="text-btn" @click="livePage('orders',{section:'orderLists',order:item.id})">查看本组委托</button>
    </view>
  </view>
</template>
<script setup>
import { onScopeDispose, ref, watch } from 'vue'
import { livePage, request, token } from '../../services/platform.js'
import { matchesListMovement } from '../../utils/spotListReductions.js'
const p = defineProps({ owner: String, flow: Object })
const busy = ref(false),
  error = ref(''),
  item = ref(null)
let generation = 0
function reset() {
  generation++
  item.value = null
  busy.value = false
  error.value = ''
}
watch([() => p.owner, () => p.flow.seq, token], reset, { flush: 'sync' })
onScopeDispose(reset)
async function open() {
  if (busy.value || !token.value) return
  const active = generation,
    link = p.flow.listReduction
  busy.value = true
  error.value = ''
  try {
    const page = await request(
      '/spot/order-lists/' +
        encodeURIComponent(link.order) +
        '/reductions?revision=' +
        encodeURIComponent(link.revision)
    )
    if (generation !== active) return
    const result = page.items?.[0]
    if (
      page.owner !== p.owner ||
      page.scope !== 'mine' ||
      page.id !== link.order ||
      !Array.isArray(page.items) ||
      page.items.length !== 1 ||
      !matchesListMovement(result, p.flow, p.owner)
    )
      throw Error('减量回执与这笔资金流水不一致')
    item.value = result
  } catch (e) {
    if (generation === active) error.value = e.message
  } finally {
    if (generation === active) busy.value = false
  }
}
</script>
<style scoped>
.list-flow {
  padding: 8px 0;
}
.list-flow .block {
  margin: 3px 0;
}
</style>
