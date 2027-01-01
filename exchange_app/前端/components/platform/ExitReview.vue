<template>
  <view v-if="valid" class="execution-review">
    <view class="line"
      ><text class="strong">{{ reviewTitle(r) }} · 成交复盘</text>
      <text>{{ info.quantity }} {{ symbol }}</text></view
    >
    <view class="path">
      <view
        ><text>触发线</text><text>{{ r.trigger }}</text></view
      >
      <view
        ><text>{{ r.workingType === 'mark' ? '触发时标记价' : '触发时成交价' }}</text
        ><text>{{ r.observed }}</text></view
      >
      <view
        ><text>成交均价</text><text>{{ info.averagePrice }}</text></view
      >
    </view>
    <view class="line"
      ><text>{{ info.bnbFee ? '折算净盈亏' : '平仓净盈亏' }}</text>
      <text class="net" :class="tone(r.net)">{{ signedEffect(r.net) }} USDT</text></view
    >
    <view v-if="r.estimate" class="line delta"
      ><text>较同量试算</text>
      <text :class="tone(r.estimate.difference)">{{ signedEffect(r.estimate.difference) }} USDT</text></view
    >
    <button class="review-toggle" :aria-expanded="expanded" @click="expanded = !expanded">
      {{ expanded ? '收起明细' : r.estimate ? '查看差额明细' : '查看盈亏明细' }} {{ expanded ? '−' : '＋' }}
    </button>
    <view v-if="expanded" class="effects">
      <view v-for="[k, v] in rows" :key="k" class="line"
        ><text>{{ k }}</text
        ><text>{{ v }}</text></view
      >
      <text v-if="r.estimate" class="help"
        >同量预计手续费 {{ r.estimate.feeAtFilled }} USDT，正差额表示节省。</text
      >
      <text class="help"
        >行情越线按触发线与触发时行情比较，成交价影响按实际成交与触发时行情比较。正数增加盈亏，负数减少盈亏。</text
      >
    </view>
    <text class="help">{{ reviewNote(info) }}</text>
  </view>
  <text v-else class="down small">成交复盘金额待核对，请刷新回执。</text>
</template>
<script setup>
import { computed, ref, watch } from 'vue'
import { reviewNote, reviewRows, reviewTitle, signedEffect } from '../../../shared/security/exit-review.js'
import { validReview } from '../../utils/closeSettlement.js'
const p = defineProps({ info: Object, order: String, symbol: String })
const expanded = ref(false)
const valid = computed(() => validReview(p.info, p.order, p.symbol))
const r = computed(() => p.info?.exitReview)
const rows = computed(() => (valid.value ? reviewRows(p.info) : []))
const tone = (n) => (n === '0' ? '' : n.startsWith('-') ? 'down' : 'up')
watch(
  () => p.order,
  () => {
    expanded.value = false
  }
)
</script>
<style scoped>
.execution-review {
  border: 1px solid #e4e9ed;
  border-radius: 6px;
  padding: 9px 10px;
  margin: 6px 0;
  background: #fff;
  color: #25333c;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
  line-height: 1.55;
  overflow-wrap: anywhere;
}
.line {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 6px;
}
.line > text {
  min-width: 0;
}
.line > text:last-child {
  text-align: right;
}
.net {
  font-weight: 650;
  font-size: 14px;
}
.path {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 4px;
  background: #f6f8fa;
  border-radius: 4px;
  margin: 7px 0;
  padding: 6px;
}
.path > view:nth-child(2) {
  text-align: center;
}
.path > view:last-child {
  text-align: right;
}
.path text {
  display: block;
}
.path text:first-child,
.help {
  color: #657582;
  font-size: 11px;
}
.help {
  display: block;
  line-height: 1.5;
  margin-top: 4px;
}
.review-toggle {
  display: block;
  margin: 4px 0 0;
  padding: 4px 0;
  background: transparent;
  color: #896300;
  text-align: left;
  font-size: 12px;
  line-height: 1.5;
}
.review-toggle::after {
  border: 0;
}
.effects {
  border-top: 1px solid #edf0f2;
  padding: 6px 0 3px;
  line-height: 1.8;
}
</style>
