<template>
  <view class="follow-ticket form-row">
    <button class="follow-switch" :aria-pressed="enabled" @click="enabled = !enabled">
      {{ enabled ? '☑' : '□' }}　成交后止盈止损
    </button>
    <view v-if="enabled" class="follow-editor">
      <text class="strong small">主单全部成交后{{ side === 'buy' ? '卖出' : '买回' }} {{ symbol }}</text>
      <SpotConditionLegs
        :draft="draft" :peg-enabled="pegEnabled" :trailing-filter="trailingFilter"
        :side="side === 'buy' ? 'sell' : 'buy'"
        :can-pick="true"
        reference-label="主单限价"
        @pick="$emit('pick', $event)"
      />
      <text class="label">后续数量</text>
      <view class="actions">
        <button v-if="proceedsAllowed" :class="['chip', { on: sizing === 'proceeds' }]" @click="sizing = 'proceeds'">锁定成交所得</button>
        <button v-if="netAllowed" :class="['chip', { on: sizing === 'net' }]" @click="sizing = 'net'">
          按实际净得
        </button>
        <button :class="['chip', { on: sizing === 'fixed' }]" @click="sizing = 'fixed'">指定数量</button>
      </view>
      <view v-if="sizing === 'fixed'" class="field"
        ><input
          v-model="draft.quantity"
          type="digit"
          class="follow-quantity"
          placeholder="后续委托数量"
        /><text>{{ symbol }}</text></view
      >
      <text v-else-if="sizing==='proceeds'" class="tiny muted">每笔买入先为后续卖单锁定。主单全成后按 {{ quantityStep('spot', symbol) }} {{ symbol }} 向下取整，多余部分退回可用余额。</text>
      <text v-else class="tiny muted"
        >扣除买入手续费后，按 {{ quantityStep('spot', symbol) }} {{ symbol }} 步长向下取整。</text
      >
      <MarginConditionOptions v-if="effect" :draft="credit" :asset="side==='buy'?symbol:'USDT'" pending />
      <PreventionChoice v-model="draft.selfTradePreventionMode" venue="spot" />
      <text v-if="sizing==='proceeds'" class="tiny muted">主单撤销或后续条件未能启用时，已锁定的成交所得全部退回。</text>
      <text v-else class="tiny muted"
        >后续单在主单全成时核对实际成交价与可用余额并冻结资金。部分成交后撤销主单，后续单随之结束。</text
      >
    </view>
  </view>
</template>
<script setup>
import { computed, ref, watch } from 'vue'
import {creditDraft} from '../../utils/marginConditions.js'
import MarginConditionOptions from './MarginConditionOptions.vue'
import SpotConditionLegs from './SpotConditionLegs.vue'
import PreventionChoice from './PreventionChoice.vue'
import { conditionKeys, conditionFields, newCondition, followUpTerms } from '../../utils/spotConditions.js'
import { quantityStep } from '../../utils/venueMarkets.js'
const p = defineProps({ owner: String, symbol: String, side: String, effect: String,pegEnabled:Boolean,trailingFilter:Object,proceedsEnabled:Boolean })
defineEmits(['pick'])
const credit=ref(creditDraft())
const enabled = ref(false),
  draft = ref(newCondition()),
  sizing = ref('net')
const netAllowed = computed(() => p.side === 'buy' && !['AUTO_REPAY', 'AUTO_BORROW_REPAY'].includes(p.effect))
const proceedsAllowed = computed(() => p.proceedsEnabled && p.side === 'buy' && !p.effect)
watch(
  [() => p.owner, () => p.symbol, () => p.side, () => p.effect, netAllowed, proceedsAllowed],
  () => {
    enabled.value = false
    credit.value=creditDraft()
    draft.value = newCondition()
    sizing.value = proceedsAllowed.value ? 'proceeds' : netAllowed.value ? 'net' : 'fixed'
  },
  { immediate: true, flush: 'sync' }
)
function terms(order) {
  return enabled.value ? followUpTerms(order,draft.value,sizing.value,credit.value,p.trailingFilter) : null
}
function applyPrice(k, field, price) {
  if (
    enabled.value &&
    conditionKeys(draft.value.mode).includes(k) &&
    conditionFields(draft.value[k]).includes(field)
  )
    draft.value[k][field] = price
}
defineExpose({ enabled, terms, applyPrice })
</script>
<style scoped>
.follow-switch {
  display: block;
  background: white;
  text-align: left;
  font-size: 14px;
  font-weight: 600;
  color: #21252b;
  line-height: 1.5;
  padding: 9px 0;
}
.follow-editor {
  display: grid;
  gap: 8px;
  border-top: 1px solid #e4e7eb;
  padding-top: 10px;
}
.actions {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
}
</style>
