<template>
  <view class="balance-sizer">
    <view class="size-heading"
      ><text>{{ closing ? '可平仓位比例' : borrow ? '可用及可借比例' : '可用余额比例' }}</text>
      <text class="size-value">{{ moving ?? percent }}%</text></view
    >
    <slider
      :value="percent"
      :min="0"
      :max="100"
      :step="1"
      :disabled="disabled"
      :block-size="16"
      activeColor="#a77c12"
      backgroundColor="#e1e6e9"
      block-color="#a77c12"
      aria-label="调整委托比例"
      @changing="moving = Number($event.detail.value)"
      @change="select($event.detail.value)"
    />
    <view class="size-stops"
      ><button
        v-for="n in [0, 25, 50, 75, 100]"
        :key="n"
        :aria-pressed="percent === n"
        :disabled="disabled"
        :class="{ chosen: percent === n }"
        @click="select(n)"
      >
        {{ n }}%
      </button></view
    >
    <text v-if="pending || error || (quote && !quote.usable)" role="status" class="size-note">
      {{ pending ? '正在核对可用额度…' : error || quote.notice }}</text
    >
    <view v-else-if="quote" class="size-detail">
      <view
        ><text>{{ closing ? '本次可平' : '预计占用' }}</text
        ><text>{{ quote.used }} {{ quote.asset }}</text></view
      >
      <view v-if="borrow"
        ><text>其中借款</text><text>{{ quote.borrow }} {{ quote.asset }}</text></view
      >
    </view>
  </view>
</template>
<script setup>
import { ref, watch } from 'vue'
const p = defineProps({
  percent: Number,
  quote: Object,
  pending: Boolean,
  error: String,
  borrow: Boolean,
  closing: Boolean,
  disabled: Boolean
})
const emit = defineEmits(['choose'])
const moving = ref(null)
watch(
  () => p.percent,
  () => {
    moving.value = null
  }
)
function select(raw) {
  const n = Number(raw)
  moving.value = null
  if (p.disabled || !Number.isInteger(n) || n < 0 || n > 100) return
  emit('choose', n)
}
</script>
<style scoped>
.balance-sizer {
  min-width: 0;
  margin: 8px 0 12px;
}
.size-heading,
.size-detail > view {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 4px;
}
.size-heading,
.size-detail,
.size-note {
  color: #657480;
  font-size: 11px;
}
.size-value,
.size-detail > view > text:last-child {
  font-variant-numeric: tabular-nums;
  color: #293640;
}
.balance-sizer slider {
  margin: 9px 5px 5px;
}
.size-stops {
  display: grid;
  grid-template-columns: repeat(5, minmax(0, 1fr));
  gap: 2px;
}
.size-stops button {
  padding: 3px 0;
  min-width: 0;
  line-height: 18px;
  background: #f6f7f8;
  font-size: 10px;
  color: #566570;
  border-radius: 4px;
  border: 0;
  margin: 0;
}
.size-stops .chosen {
  background: #fff1c7;
  color: #795809;
}
.size-detail,
.size-note {
  display: block;
  margin-top: 4px;
  overflow-wrap: anywhere;
}
.size-detail > view > text:last-child {
  text-align: right;
}
.size-note {
  color: #80561b;
}
</style>
