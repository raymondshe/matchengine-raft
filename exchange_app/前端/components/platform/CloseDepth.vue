<template>
  <view class="close-depth">
    <view class="row-between"><text class="strong">平仓盘口试算</text><button class="text-btn" @click="$emit('refresh')">刷新盘口</button></view>
    <text class="depth-price">{{ depth.quantity }} <text class="small">{{ symbol }} 可立即成交</text></text>
    <text class="small">{{ depthOutcomes[depth.outcome] }} · 未成交 {{ depth.unfilled }} {{ symbol }}</text>
    <template v-if="depth.averagePrice">
      <view class="list-row"><text>预计成交均价</text><text>{{ depth.averagePrice }} USDT</text></view>
      <view class="list-row"><text>本次释放保证金</text><text>{{ depth.margin }} USDT</text></view>
      <view class="list-row"><text>预计已实现盈亏</text><text :class="{ down: depth.realizedPnl.startsWith('-') }">{{ depth.realizedPnl }} USDT</text></view>
      <view class="list-row"><text>预计吃单手续费</text><text>{{ depth.feeDue }} USDT</text></view>
      <view class="list-row"><text>预计可用余额变动</text><text class="strong">{{ depth.netAtQuotedFee }} USDT</text></view>
      <button class="text-btn depth-level-toggle" @click="expanded=!expanded">{{ expanded?'收起成交价档':'查看成交价档' }} · {{ depth.levelCount }} 档</button>
      <view v-if="expanded" class="price-levels">
        <view class="row-between tiny muted"><text>成交价 · USDT</text><text>数量 · {{ symbol }}</text></view>
        <view v-for="l in depth.levels" :key="l.price" class="row-between small"><text>{{ l.price }}</text><text>{{ l.quantity }}</text></view>
        <text v-if="depth.levelCount>depth.levels.length" class="tiny muted">显示最优 {{ depth.levels.length }} 档</text>
      </view>
    </template>
    <text class="tiny muted">盘口 #{{ depth.bookRevision }} · {{ chartDate(depth.atMs,'Asia/Shanghai','MM-DD HH:mm:ss.SSS') }} 北京时间</text>
    <text class="tiny muted">试算使用当前盘口和吃单费率。实际成交及费用减免以结算凭证为准。</text>
  </view>
</template>
<script setup>
import { ref } from 'vue'
import { chartDate } from '../../utils/chart.js'
import { depthOutcomes } from '../../utils/closeSettlement.js'
defineProps({ depth: Object, symbol: String })
defineEmits(['refresh'])
const expanded = ref(false)
</script>
<style scoped>
.close-depth { display:flex; flex-direction:column; gap:5px; padding:9px 0; border-bottom:1px solid var(--line); }
.close-depth .list-row { padding:3px 0; border:0; }
.depth-price { font-size:22px; font-weight:650; font-variant-numeric:tabular-nums; }
.depth-level-toggle { align-self:flex-start; margin:0; }
.price-levels { background:#f6f8fa; border-radius:6px; padding:7px 10px; }
</style>
