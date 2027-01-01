<template>
  <view class="payee-picker">
    <view class="payee-options">
      <button
        :class="['chip', { on: !modelValue }]"
        :disabled="disabled"
        @click="$emit('update:modelValue', null)"
      >
        本次填写
      </button>
      <button
        v-for="r in items"
        :key="r.id"
        :class="['chip', { on: r.id === modelValue?.id && r.revision === modelValue?.revision }]"
        :disabled="disabled"
        @click="$emit('update:modelValue', reference(r))"
      >
        {{ r.label || channelNames[channel] }} · {{ r.masked }}
      </button>
    </view>
    <text v-if="stale" class="small warning-text block">原收款方式已变化，请重新选择。</text>
    <text v-if="error" class="small warning-text block"
      >{{ error }} <button class="text-btn" @click="load">重新读取</button></text
    >
    <button
      v-if="ready && !items.length"
      class="text-btn"
      @click="livePage('p2p', { mode: 'paymentMethods' })"
    >
      添加常用收款方式
    </button>
  </view>
</template>
<script setup>
import { computed, ref, watch, onScopeDispose } from 'vue'
import { request, token, livePage } from '../../services/platform.js'
import { channelNames } from '../../utils/p2pQuote.js'
import { reference, validCard } from '../../utils/payees.js'
import { useChartVisibility } from '../chart/navigation.js'
const p = defineProps({ owner: String, channel: String, modelValue: Object, disabled: Boolean })
defineEmits(['update:modelValue'])
const items = ref([]),
  ready = ref(false),
  error = ref(''),
  visible = useChartVisibility()
const stale = computed(
  () =>
    p.modelValue &&
    ready.value &&
    !items.value.some((r) => r.id === p.modelValue.id && r.revision === p.modelValue.revision)
)
let version = 0
async function load() {
  const v = ++version
  items.value = []
  ready.value = false
  error.value = ''
  if (!p.owner || !token.value || !visible.value) return
  try {
    const r = await request('/c2c/payment-methods')
    if (v !== version) return
    if (r.owner !== p.owner || !Array.isArray(r.items) || !r.items.every(validCard))
      throw Error('无法核对本人收款方式')
    items.value = r.items.filter((x) => x.channel === p.channel)
    ready.value = true
  } catch (e) {
    if (v === version) error.value = e.message
  }
}
watch([() => p.owner, () => p.channel, token, visible], load, { immediate: true, flush: 'sync' })
onScopeDispose(() => version++)
</script>
<style scoped>
.payee-picker {
  margin: 5px 0 8px;
}
.payee-options {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.payee-options .on {
  border: 1px solid #3e4a55;
  background: white;
  color: #17212b;
}
</style>
