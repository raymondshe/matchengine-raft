<template>
  <view class="funding-payments">
    <view class="row-between">
      <text class="strong">{{ symbol ? symbol + ' / USDT' : '全部永续合约' }} · 资金费账单</text>
      <button class="text-btn" :disabled="busy" @click="read">刷新账单</button>
    </view>
    <button class="text-btn small cover-records" @click="livePage('fundingCover',{symbol:symbol||'',section:'history'})">补足授权与划转记录 ›</button>
    <text v-if="error" class="small down block" role="alert">{{ error }}</text>
    <view v-for="p in items" :key="p.seq" class="funding-entry">
      <view class="row-between">
        <text class="strong">{{ p.symbol }} · {{ p.side === 'long' ? '多仓' : '空仓' }}</text>
        <text class="strong numeric" :class="{ up: p.direction === 'receive', down: p.direction === 'pay' }"
          >{{ signedFunding(p.income) }} USDT</text
        >
      </view>
      <text class="small block"
        >{{ when(p.endsMs / 1000) }} · 资金费率 {{ signedFunding(p.ratePercent) }}%</text
      >
      <text class="tiny muted block">结算标记价 {{ p.mark }} × {{ p.quantity }} {{ p.symbol }}</text>
      <text v-if="p.fromFree != null" class="tiny muted block"
        >可用余额支付 {{ p.fromFree }} · 逐仓保证金支付 {{ p.fromMargin }} USDT</text
      >
      <text v-if="p.shortfall !== '0'" class="tiny block"
        >应收付 {{ p.expected }} · 未收付 {{ p.shortfall }} USDT</text
      >
      <text class="tiny muted block" selectable>仓位 {{ p.contract }}</text>
      <text class="tiny muted block" selectable>流水号 {{ p.ref }}</text>
    </view>
    <text v-if="!items.length && !error" class="small muted block">{{
      busy ? '读取中…' : '暂无资金费账单'
    }}</text>
    <view v-if="trail.length || next" class="row-between">
      <button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button>
      <text class="tiny muted">第 {{ trail.length + 1 }} 页</text>
      <button class="chip" :disabled="busy || !next" @click="forward">下一页</button>
    </view>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { token, request, when, livePage } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import { validFundingPayment, signedFunding } from '../../utils/perpFunding.js'
const p = defineProps({ owner: String, symbol: String })
const visible = useChartVisibility()
const path = computed(() =>
  visible.value && p.owner
    ? '/funding/payments' + (p.symbol ? '?symbol=' + encodeURIComponent(p.symbol) : '')
    : ''
)
const { items, trail, next, error, busy, read, forward, back } = useExitPages(path, {
  request,
  token,
  revision: computed(() => p.owner),
  validate: (r) =>
    r.owner === p.owner && r.scope === 'mine' && r.items.every((v) => validFundingPayment(v, p.symbol))
})
</script>
<style scoped>
.funding-payments {
  display: grid;
  gap: 10px;
}
.funding-entry {
  border-top: 1px solid #eceef0;
  padding: 10px 0;
  line-height: 1.6;
  overflow-wrap: anywhere;
}
</style>
