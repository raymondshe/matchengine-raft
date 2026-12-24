<template>
  <view class="conditional-fields">
    <text class="label">触发来源</text
    ><view class="choices"
      ><button
        v-for="s in ['mark', 'contract']"
        :key="s"
        class="chip"
        :class="{ chosen: draft.source === s }"
        @click="draft.source = s"
      >
        {{ sourceName(s) }}
      </button></view
    >
    <text class="label">触发条件</text
    ><view class="choices"
      ><button
        v-for="d in ['above', 'below']"
        :key="d"
        class="chip"
        :class="{ chosen: draft.direction === d }"
        @click="draft.direction = d"
      >
        {{ directionText(d) }}
      </button></view
    >
    <view class="field"
      ><input
        v-model="draft.price"
        class="algo-trigger"
        type="digit"
        aria-label="条件触发价"
        placeholder="触发价"
      /><text>USDT</text></view
    >
    <button
      class="text-btn small algo-chart-pick"
      @click="
        $emit('pick', {
          key: 'openCondition',
          field: 'trigger',
          label: '开仓触发价',
          source: draft.source === 'mark' ? 'venue-mark' : 'venue-perp'
        })
      "
    >
      图上取触发价
    </button>
    <button
      class="text-btn small protect-gap"
      :aria-pressed="draft.protect"
      @click="draft.protect = !draft.protect"
    >
      {{ draft.protect ? '☑' : '□' }}　价差保护 · {{ market.rules.conditionalOpen.protectionBps / 100 }}%
    </button>
    <text v-if="draft.protect" class="tiny muted"
      >触发价达到后，标记价与合约成交价的偏离回到约定范围才提交子单。</text
    >
    <text class="tiny muted">等待触发期间不冻结保证金。触发时按账户可用余额和本站盘口执行。</text>
  </view>
</template>
<script setup>
import { ref, watch } from 'vue'
import { sourceName, directionText, conditionalTerms } from '../../utils/perpConditions.js'
const p = defineProps({ owner: String, side: String, symbol: String, market: Object })
defineEmits(['pick'])
const draft = ref({})
watch(
  [() => p.owner, () => p.side, () => p.symbol],
  () => {
    draft.value = {
      source: 'mark',
      direction: p.side === 'buy' ? 'above' : 'below',
      price: '',
      protect: false
    }
  },
  { immediate: true, flush: 'sync' }
)
function terms() {
  return conditionalTerms(draft.value, p.market)
}
function applyPrice(key, field, price, source) {
  if (
    key === 'openCondition' &&
    field === 'trigger' &&
    source === (draft.value.source === 'mark' ? 'venue-mark' : 'venue-perp')
  )
    draft.value.price = price
}
defineExpose({ terms, applyPrice })
</script>
<style scoped>
.conditional-fields {
  display: grid;
  gap: 7px;
  padding: 10px 0;
}
.choices {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.choices .chip {
  margin: 0;
}
.chosen {
  background: #e9edf1;
  color: #191f24;
  font-weight: 600;
}
.conditional-fields .text-btn {
  justify-self: start;
  margin: 0;
}
.conditional-fields input {
  min-width: 0;
  flex: 1;
}
.conditional-fields .tiny {
  line-height: 1.5;
}
</style>
