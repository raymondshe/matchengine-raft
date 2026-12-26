<template>
  <view v-if="plan && point" class="stack exit-trigger-chart">
    <view class="panel pad">
      <view class="section-head"
        ><text class="h3">{{ plan.symbol }}/USDT · {{ conditional?(plan.side==='buy'?'条件开多':'条件开空'):plan.side === 'long' ? '多仓' : '空仓' }}</text>
        <text class="small">{{ conditional?conditionalStates[plan.state]:entry ? entryState(plan.state) : exitStateText(plan) }}</text></view
      >
      <ExitPriceProtection v-if="plan.exitProtection" :rule="plan.exitProtection"/>
      <view class="tabs">
        <button
          v-for="s in samples"
          :key="s.key"
          :class="['tab', { on: selected === s.key }]"
          :aria-pressed="selected === s.key"
          @click="selected = s.key"
        >
          {{ s.title }}
        </button>
      </view>
      <text class="strong block exit-chart-price">{{ point.label }} {{ point.price }} USDT</text>
      <text class="small block exit-chart-time"
        >{{ stamp }} · {{ exitSource(point.source==='venue-mark'?'mark':'contract')
        }}<template v-if="point.sampleSeq"> #{{ point.sampleSeq }}</template></text
      >
      <text v-if="conditional && plan.child" class="small block">开仓委托已成交 {{plan.child.filled}} / {{plan.child.quantity}} {{plan.symbol}}</text>
      <text v-if="plan.order" class="small block"
        >只减仓委托已成交 {{ plan.order.filled }} / {{ plan.order.quantity }} {{ plan.symbol }}</text
      >
      <text v-if="plan.reason" class="small block">{{ plan.reason }}</text>
    </view>
    <ChartPanel
      v-if="sourceReady"
      :key="plan.id + selected"
      :symbol="point.symbol"
      venue="perp"
      :initial-reference="point"
      :initial-zone="zone"
      @zone-change="zone = $event"
    />
    <view v-else class="panel pad"
      ><text>{{ candleError || '正在定位行情时刻…' }}</text>
      <button v-if="candleError" class="chip" @click="locate">重试</button></view
    >
  </view>
  <view v-else class="panel pad"
    ><text>{{ error || (busy ? '正在读取合约条件记录…' : '没有可复盘的合约条件行情') }}</text>
    <button v-if="error" class="chip" @click="read">重试</button></view
  >
</template>
<script setup>
import { computed, ref, watch, onScopeDispose } from 'vue'
import {conditionalStates,conditionalSamples,validConditional} from '../../utils/perpConditions.js'
import {entryState,entryChartSamples,validEntryProtection} from '../../utils/entryExits.js'
import ExitPriceProtection from '../chart/ExitPriceProtection.vue'
import ChartPanel from '../ChartPanel.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { token, profile, request } from '../../services/platform.js'
import {
  chartClockLabel,
  chartPreferenceKey,
  explicitChartZone,
  preferredChartZone,
  zoneName
} from '../../utils/chart.js'
import { exitChartSamples, exitSource, exitStateText, validExitPlan } from '../../utils/positionExits.js'

const p = defineProps({ id: String, initialZone: String, entry:Boolean, conditional:Boolean })
const visible = useChartVisibility()
const owner = computed(() => profile.value?.user?.id)
const path = computed(() =>
  visible.value && owner.value && p.id ? (p.conditional?'/perp/conditions?id=':p.entry?'/positions/entry-exits?id=':'/positions/exits?strategy=all&id=') + encodeURIComponent(p.id) : ''
)
const { items, busy, error, read } = useExitPages(path, {
  token,
  request,
  validate: (r) =>
    r.scope === 'mine' &&
    r.owner === owner.value &&
    r.items.length <= 1 &&
    r.items.every((x) => x.id === p.id && x.owner === owner.value && (p.conditional?validConditional(x):p.entry?validEntryProtection(x):validExitPlan(x)))
})
const plan = computed(() => items.value[0])
const samples = computed(() => p.conditional?conditionalSamples(plan.value):p.entry?entryChartSamples(plan.value):exitChartSamples(plan.value))
const selected = ref('')
watch(
  samples,
  (list) => {
    if (!list.some((s) => s.key === selected.value)) selected.value = list[0]?.key || ''
  },
  { immediate: true, flush: 'sync' }
)
const point = computed(() => samples.value.find((s) => s.key === selected.value)?.point)
const zone = ref(
  explicitChartZone(p.initialZone) || preferredChartZone(uni.getStorageSync(chartPreferenceKey))
)
const stamp = computed(() =>
  point.value
    ? chartClockLabel(point.value.eventTime, zone.value, 'YYYY-MM-DD HH:mm:ss.SSS') + ' ' + zoneName(zone.value)
    : ''
)
const anchor = computed(() => {
  const q = point.value
  return q
    ? '/klines?source=' +
        q.source +
        '&symbol=' +
        q.symbol +
        '&interval=1m&startTime=' +
        q.openTime +
        '&endTime=' +
        (q.openTime + 59999) +
        '&limit=1'
    : ''
})
const sourceReady = ref(false),
  candleError = ref('')
let version = 0
async function locate() {
  const current = ++version,
    url = anchor.value,
    open = point.value?.openTime
  sourceReady.value = false
  candleError.value = ''
  if (!url || !visible.value || !token.value) return
  try {
    const candles = await request(url)
    if (current !== version) return
    if (!Array.isArray(candles) || candles[0]?.[0] !== open)
      throw Error('该行情源没有覆盖此时刻的一分钟 K 线')
    sourceReady.value = true
  } catch (e) {
    if (current === version) candleError.value = e.message || '读取行情失败'
  }
}
watch([anchor, visible, token], locate, { immediate: true, flush: 'sync' })
onScopeDispose(() => {
  version++
})
</script>
<style scoped>
.exit-trigger-chart .tabs {
  margin: 8px 0;
  flex-wrap: wrap;
}
.exit-trigger-chart .block {
  margin: 5px 0;
}
</style>
