<template>
  <view class="margin-credit-history">
    <text class="block strong"
      >{{ marginEffects[plan.marginCredit.sideEffectType] }} · {{ plan.symbol }}/USDT</text
    >
    <text class="tiny muted block" selectable>条件单 {{ plan.id }}</text>
    <text class="small block"
      >设单借款 {{ plan.marginCredit.borrowed }} {{ plan.asset }} · 该笔剩余本金
      {{ plan.marginCredit.openPrincipal }} {{ plan.asset }}</text
    >
    <text v-if="error" class="small down" role="alert">{{ error }}</text>
    <view v-for="e in items" :key="e.seq" class="credit-event">
      <view class="row-between"
        ><text class="strong small"
          >{{ e.action === 'borrow' ? '借入' : '还款' }} {{ e.amount }} {{ e.asset }}</text
        ><text class="tiny muted">{{ loanSources[e.source] || e.source }}</text></view
      >
      <text class="small block">本金 {{ e.principal }} · 利息 {{ e.interest }}</text>
      <text v-if="e.allocatedPrincipal" class="small block"
        >归还本组借款本金 {{ e.allocatedPrincipal }} {{ e.asset }}</text
      >
      <text class="tiny muted block">{{ when(e.created) }}</text>
      <text v-if="e.order" selectable class="tiny muted block">委托 {{ e.order }}</text>
      <button v-if="e.fill" class="chip" @click="livePage('fillChart', { order: e.order, fill: e.fill.seq })">
        成交 #{{ e.fill.seq }} · {{ e.fill.price }} USDT · 回看 K 线
      </button>
    </view>
    <text v-if="!items.length && !busy && !error" class="muted small block">尚无本组借还流水</text>
    <view class="actions"
      ><button class="chip" :disabled="busy" @click="read">刷新流水</button>
      <button v-if="trail.length" class="chip" :disabled="busy" @click="back">上一页</button
      ><button v-if="next" class="chip" :disabled="busy" @click="forward">下一页</button></view
    >
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { marginEffects, loanSources } from '../../utils/marginCredit.js'
import { validCreditEvent } from '../../utils/marginConditions.js'
import { token, request, when, livePage } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
const p = defineProps({ plan: Object, owner: String }),
  visible = useChartVisibility()
const { items, error, busy, read, back, forward, trail, next } = useExitPages(
  computed(() =>
    visible.value && p.owner === p.plan.owner ? '/margin/history?plan=' + encodeURIComponent(p.plan.id) : ''
  ),
  {
    token,
    request,
    validate: (r) =>
      r.owner === p.owner && r.plan === p.plan.id && r.items.every((e) => validCreditEvent(e, p.plan.id,p.plan.symbol)),
    interval: 5000
  }
)
</script>
<style scoped>
.margin-credit-history {
  display: grid;
  gap: 8px;
}
.credit-event {
  padding: 10px 0;
  border-bottom: 1px solid var(--line);
  overflow-wrap: anywhere;
}
.credit-event .block {
  margin-top: 4px;
}
</style>
