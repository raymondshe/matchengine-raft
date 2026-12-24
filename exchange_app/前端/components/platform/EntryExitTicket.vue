<template>
  <view class="form-row entry-exit-ticket">
    <button class="entry-switch" :aria-pressed="enabled" @click="enabled = !enabled">
      {{ enabled ? '☑' : '□' }}　开仓止盈止损
    </button>
    <view v-if="enabled" class="entry-fields">
      <view class="tabs"
        ><button
          v-for="s in sources"
          :key="s[0]"
          class="chip"
          :class="{ chosen: draft.source === s[0] }"
          @click="draft.source = s[0]"
        >
          {{ s[1] }}
        </button></view
      >
      <view class="tabs"
        ><button
          v-for="s in modes"
          :key="s[0]"
          class="chip"
          :class="{ chosen: draft.mode === s[0] }"
          @click="changeMode(s[0])"
        >
          {{ s[1] }}
        </button></view
      >
      <view v-for="k in ['takeProfit', 'stopLoss']" :key="k" class="entry-leg">
        <text class="entry-leg-title">{{ legName(k) }}</text>
        <view class="field"
          ><input
            v-model="draft[k]"
            type="digit"
            :class="'entry-' + k"
            :placeholder="units[draft.mode]"
          /><text>{{ draft.mode === 'offset' || draft.mode === 'roi' ? '%' : 'USDT' }}</text></view
        >
        <button
          v-if="draft.mode === 'price'"
          class="text-btn small"
          @click="
            $emit('pick', {
              key: k,
              field: 'trigger',
              label: legName(k) + '触发价',
              source: draft.source === 'mark' ? 'venue-mark' : 'venue-perp'
            })
          "
        >
          图上取价
        </button>
      </view>
      <button v-if="validProtectionRule(rule)" class="chip entry-spread-toggle" :aria-pressed="!!draft.priceProtect" @click="draft.priceProtect=!draft.priceProtect">{{draft.priceProtect?'☑':'□'}}　价差保护 · {{percentLimit(rule)}}</button>
      <text v-if="draft.priceProtect" class="tiny muted">触发时两价偏离超限将继续等待，直至同时满足触发价和价差上限。</text>
      <text class="tiny muted"
        >首笔成交后生效。按主单数量上限平本合约同向可平仓位，包含此前持仓。两侧均使用保护市价。</text
      >
      <text v-if="draft.mode === 'pnl' || draft.mode === 'roi'" class="tiny muted"
        >按主单数量、价格和杠杆换算触发价，估算未计手续费、滑点及资金费。</text
      >
    </view>
  </view>
</template>
<script setup>
import { validProtectionRule,percentLimit } from '../../utils/exitProtection.js'
import { ref, watch } from 'vue'
import { entryTerms, legName } from '../../utils/entryExits.js'
const p = defineProps({ owner: String, symbol: String, side: String,rule:Object })
defineEmits(['pick'])
const initial = () => ({ source: 'mark', mode: 'price', takeProfit: '', stopLoss: '' })
const draft = ref(initial()),
  enabled = ref(false)
const sources = [
  ['mark', '标记价'],
  ['contract', '合约成交价']
]
const modes = [
  ['price', '触发价格'],
  ['offset', '价格涨跌幅'],
  ['roi', '收益率'],
  ['pnl', '盈亏额']
]
const units = { price: '触发价格', offset: '变动幅度', roi: '收益率幅度', pnl: '盈亏金额' }
function changeMode(mode) {
  if (mode !== draft.value.mode) Object.assign(draft.value, { mode, takeProfit: '', stopLoss: '' })
}
function terms(order, limitPrice, market) {
  if (!enabled.value) return null
  const reference =
    order.type === 'market'
      ? draft.value.source === 'mark'
        ? market?.mark?.price
        : market?.fills?.[0]?.price
      : limitPrice
  return entryTerms(draft.value, order, reference,market?.rules?.exitPriceProtection)
}
function applyPrice(k, field, price, source) {
  if (
    enabled.value &&
    draft.value.mode === 'price' &&
    ['takeProfit', 'stopLoss'].includes(k) &&
    field === 'trigger' &&
    source === (draft.value.source === 'mark' ? 'venue-mark' : 'venue-perp')
  )
    draft.value[k] = price
}
watch(
  [() => p.owner, () => p.symbol, () => p.side],
  () => {
    enabled.value = false
    draft.value = initial()
  },
  { flush: 'sync' }
)
defineExpose({ enabled, terms, applyPrice })
</script>
<style scoped>
.entry-switch {
  background: white;
  text-align: left;
  font-weight: 600;
  color: #20262c;
  padding: 9px 0;
  font-size: 14px;
}
.entry-fields {
  display: grid;
  gap: 8px;
}
.entry-fields .tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}
.chosen {
  background: #e9edf1;
  font-weight: 650;
}
.entry-leg {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  grid-template-areas: 'title pick' 'price price';
  align-items: center;
  gap: 3px 7px;
  font-size: 13px;
}
.entry-leg-title {
  grid-area: title;
}
.entry-leg .text-btn {
  grid-area: pick;
  margin: 0;
}
.entry-leg .field {
  grid-area: price;
  min-width: 0;
}
.entry-leg input {
  min-width: 0;
  flex: 1;
}
.entry-fields .tiny {
  line-height: 1.55;
}
</style>
