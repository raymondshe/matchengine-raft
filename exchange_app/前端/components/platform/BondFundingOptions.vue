<template>
  <view v-if="shortage" class="bond-funding-options">
    <text class="small">资金账户可用 {{ available }} USDT，本次还差 {{ shortage }} USDT。</text>
    <view class="choices">
      <button class="chip" @click="livePage('funds', { mode: 'transfer', to: 'funding' })">
        向资金账户划转
      </button>
      <button class="chip" @click="livePage('convert', { mode: 'fundingUsdt' })">闪兑为 USDT</button>
    </view>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import Decimal from 'decimal.js'
import { free, livePage, profile } from '../../services/platform.js'
const p = defineProps({ quantity: String, owner: String })
const available = computed(() => free('funding', 'USDT'))
const shortage = computed(() => {
  if (!p.owner || profile.value?.user?.id !== p.owner || !/^\d+(?:\.\d{1,6})?$/.test(p.quantity)) return ''
  const gap = new Decimal(p.quantity).minus(available.value)
  return gap.gt(0) ? gap.toFixed() : ''
})
</script>
<style scoped>
.bond-funding-options {
  display: grid;
  gap: 8px;
}
.choices {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
</style>
