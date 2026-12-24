<template>
  <view v-if="context" class="xlan-hint small">
    <view class="line">
      <text class="strong">{{ scopes[context.market] }} · XLAN {{ xlanModes[context.mode] }}</text>
      <text v-if="quote && context.mode === 'auto'" class="tiny muted">抵扣额度 {{ quote.amount }}</text>
    </view>
    <view v-for="r in quote?.lines || []" :key="r.label" class="line">
      <text class="muted">{{ r.label }}</text>
      <text v-if="r.state === 'spent'" class="numeric"
        >用 {{ r.delta.slice(1) }} XLAN · 返 {{ r.refund }} {{ context.asset }}</text
      >
      <text v-else-if="r.state === 'earned'" class="numeric">累积 +{{ r.delta }} XLAN</text>
      <text v-else>{{ xlanStates[r.state] }}</text>
    </view>
    <text v-if="quote?.holding && context.mode === 'auto'" class="tiny muted block holding-hint"
      >持币门槛 {{ quote.holding.floor }} · 实际保留 {{ quote.holding.keepFree }} XLAN</text
    >
    <text class="tiny muted block">{{
      quote
        ? (quote.cause ? limits[quote.cause] + ' · ' : '') + '按单笔成交试算，不预扣。以实际成交为准。'
        : (context.mode === 'auto' ? '最多返还 20% 至资金账户。' : '按实收手续费折算值的 5% 累积。') +
          '按成交时的设置结算。'
    }}</text>
  </view>
</template>
<script setup>
import { computed, shallowRef, watch } from 'vue'
import { request, profile, token } from '../../services/platform.js'
import { previewInput, checkProjection, limits, scopes } from '../../utils/xlanRules.js'
import { xlanModes, xlanStates } from '../../utils/xlan.js'
import { useChartVisibility } from '../chart/navigation.js'
const props = defineProps({ review: Object })
const visible = useChartVisibility()
const key = computed(() => JSON.stringify(previewInput(props.review, profile.value)))
const context = computed(() => JSON.parse(key.value))
const quote = shallowRef(null)
watch(
  [key, visible, token],
  ([k, shown, session], _, cleanup) => {
    quote.value = null
    const ref = JSON.parse(k)
    if (!ref?.input || !session || !shown) return
    let active = true,
      timer
    cleanup(() => {
      active = false
      clearTimeout(timer)
    })
    async function load() {
      const start = Date.now()
      quote.value = null
      let delay = 12000
      try {
        const q = await request('/fees/xlan/preview', 'POST', ref.input)
        if (!active || Date.now() - start > 8000) return
        const lines = checkProjection(ref, q)
        const left = q.resetMs - q.serverMs - (Date.now() - start)
        if (lines && left > 0) {
          quote.value = {
            amount: q.spendable,
            holding: q.holding,
            lines,
            cause: lines.find((r) => r.limitedBy)?.limitedBy
          }
          delay = Math.min(delay, left)
        } else if (left <= 0) delay = 750
      } catch {
        /* Optional preview never blocks trading. */
      } finally {
        if (active) timer = setTimeout(load, delay)
      }
    }
    load()
  },
  { immediate: true, flush: 'sync' }
)
</script>
<style scoped>
.xlan-hint {
  border-top: 1px solid #eaedf1;
  margin-top: 7px;
  padding-top: 6px;
  line-height: 1.65;
  overflow-wrap: anywhere;
}
.line {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: center;
  gap: 2px 8px;
}
.line .numeric {
  text-align: right;
}
</style>
