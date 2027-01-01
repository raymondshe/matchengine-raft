<template>
  <view class="spread-receipt">
    <text class="heading">价差保护 · {{ percentLimit(rule) }}</text>
    <view v-for="s in rule.samples" :key="s.leg + String(s.qualified)" class="sample">
      <text class="result"
        >{{ s.leg === 'takeProfit' ? '止盈' : '止损' }}{{ s.qualified ? '放行' : '首次暂缓' }} · 价差
        {{ observedPercent(s) }}</text
      >
      <text>标记价 {{ s.markPrice }} · 成交价 {{ s.tradePrice }} USDT</text>
    </view>
  </view>
</template>
<script setup>
import { percentLimit, observedPercent } from '../../utils/exitProtection.js'
defineProps({ rule: { type: Object, required: true } })
</script>
<style scoped>
.spread-receipt {
  margin: 8px 0;
  padding: 8px 10px;
  border-left: 2px solid #e4ae23;
  background: #faf9f5;
  color: #46545e;
  font-size: 12px;
  line-height: 1.55;
  font-variant-numeric: tabular-nums;
}
.spread-receipt .heading,
.spread-receipt .result {
  font-weight: 600;
  color: #253039;
}
.spread-receipt .sample {
  display: grid;
  gap: 1px;
  margin-top: 4px;
}
</style>
